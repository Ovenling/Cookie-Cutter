#![allow(unsafe_code)]
//! EGL/GL ownership boundary for the editor. All calls stay on the main thread.
#[path = "graphics/blur.rs"]
mod blur;
#[path = "graphics/readback.rs"]
mod readback;
pub use readback::Readback;

use crate::Result;
use glow::HasContext;
use khronos_egl as egl;
use std::{ffi::c_void, rc::Rc, sync::Arc};
use wayland_client::{Connection, Proxy, protocol::wl_surface::WlSurface};
use wayland_egl::WlEglSurface;

struct EglState {
    api: egl::DynamicInstance<egl::EGL1_4>,
    platform: Platform,
    display: egl::Display,
    context: Option<egl::Context>,
    preparation_surface: Option<egl::Surface>,
    // Retain the native display until after EGL termination, including errors.
    _connection: Option<Connection>,
}

// EGL_KHR_platform_wayland and EGL_EXT_platform_wayland use the same token.
const EGL_PLATFORM_WAYLAND: egl::Enum = 0x31D8;
const EGL_PLATFORM_X11: egl::Enum = 0x31D5;
type GetPlatformDisplayExt =
    unsafe extern "system" fn(egl::Enum, *mut c_void, *const egl::Int) -> *mut c_void;
type CreatePlatformWindowSurfaceExt = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const egl::Int,
) -> *mut c_void;

enum Platform {
    Core,
    Ext(CreatePlatformWindowSurfaceExt),
}

impl Platform {
    fn connect(
        api: &egl::DynamicInstance<egl::EGL1_4>,
        connection: Option<&Connection>,
    ) -> Result<(Self, egl::Display)> {
        let extensions = api.query_string(None, egl::EXTENSIONS)?.to_str()?;
        let supports = |name| {
            extensions
                .split_ascii_whitespace()
                .any(|extension| extension == name)
        };
        let (platform, native, khr, ext) = if let Some(connection) = connection {
            (
                EGL_PLATFORM_WAYLAND,
                connection.backend().display_ptr().cast(),
                "EGL_KHR_platform_wayland",
                "EGL_EXT_platform_wayland",
            )
        } else {
            // EGL opens its own Xlib connection to the same DISPLAY as x11rb.
            (
                EGL_PLATFORM_X11,
                egl::DEFAULT_DISPLAY,
                "EGL_KHR_platform_x11",
                "EGL_EXT_platform_x11",
            )
        };
        if let Some(core) = api.upcast::<egl::EGL1_5>()
            && supports(khr)
        {
            // SAFETY: match the platform token to a retained wl_display or
            // EGL_DEFAULT_DISPLAY for X11. The attribute list is terminated.
            let display =
                unsafe { core.get_platform_display(platform, native, &[egl::ATTRIB_NONE]) }?;
            return Ok((Self::Core, display));
        }
        if !supports("EGL_EXT_platform_base") || !supports(ext) {
            return Err(format!("Missing EGL platform extension {ext}").into());
        }
        let get_display = api
            .get_proc_address("eglGetPlatformDisplayEXT")
            .ok_or("eglGetPlatformDisplayEXT unavailable")?;
        let create_window = api
            .get_proc_address("eglCreatePlatformWindowSurfaceEXT")
            .ok_or("eglCreatePlatformWindowSurfaceEXT unavailable")?;
        // SAFETY: the advertised EGL_EXT_platform_base extension defines these
        // exact ABI signatures; the retained EGL instance owns both functions.
        let get_display: GetPlatformDisplayExt = unsafe { std::mem::transmute(get_display) };
        let create_window: CreatePlatformWindowSurfaceExt =
            unsafe { std::mem::transmute(create_window) };
        // SAFETY: native is the platform-specific display above and the attribute list is terminated.
        let display = unsafe { get_display(platform, native, [egl::NONE].as_ptr()) };
        if display.is_null() {
            return Err(format!("eglGetPlatformDisplayEXT: {:?}", api.get_error()).into());
        }
        // SAFETY: the extension returned a non-null EGLDisplay.
        Ok((Self::Ext(create_window), unsafe {
            egl::Display::from_ptr(display)
        }))
    }

    fn window(
        &self,
        api: &egl::DynamicInstance<egl::EGL1_4>,
        display: egl::Display,
        config: egl::Config,
        native: *mut c_void,
    ) -> Result<egl::Surface> {
        match self {
            Self::Core => {
                // SAFETY: native is a live wl_egl_window or a pointer to an Xlib
                // Window value, matching the selected EGL platform.
                Ok(unsafe {
                    api.upcast::<egl::EGL1_5>()
                        .ok_or("EGL 1.5 unavailable")?
                        .create_platform_window_surface(
                            display,
                            config,
                            native,
                            &[egl::ATTRIB_NONE],
                        )
                }?)
            }
            Self::Ext(create) => {
                // SAFETY: same window/display lifetimes as the core path, with
                // the EGL_EXT_platform_base ABI and a terminated EGLint list.
                let surface = unsafe {
                    create(
                        display.as_ptr(),
                        config.as_ptr(),
                        native,
                        [egl::NONE].as_ptr(),
                    )
                };
                if surface.is_null() {
                    return Err(format!(
                        "eglCreatePlatformWindowSurfaceEXT: {:?}",
                        api.get_error()
                    )
                    .into());
                }
                // SAFETY: the extension returned a valid non-null EGLSurface.
                Ok(unsafe { egl::Surface::from_ptr(surface) })
            }
        }
    }
}

type SwapDamage =
    unsafe extern "system" fn(*mut c_void, *mut c_void, *const egl::Int, egl::Int) -> egl::Boolean;

pub struct Graphics {
    blur: blur::Blur,
    swap_damage: Option<SwapDamage>,
    egl: Rc<EglState>,
    config: egl::Config,
    pub gl: Arc<glow::Context>,
    pub software: bool,
    buffer_age: bool,
    prepared_painters: Vec<egui_glow::Painter>,
}

pub struct Window {
    pub surface: egl::Surface,
    egl: Rc<EglState>,
    _native: Option<WlEglSurface>,
}

impl Drop for Window {
    fn drop(&mut self) {
        // Retiring one window must not unbind the preparation context: callers
        // may still need it to delete the other monitors' textures and painters.
        if self.egl.api.get_current_display() == Some(self.egl.display)
            && [egl::DRAW, egl::READ]
                .into_iter()
                .any(|target| self.egl.api.get_current_surface(target) == Some(self.surface))
        {
            let _ = self
                .egl
                .api
                .make_current(self.egl.display, None, None, None);
        }
        let _ = self.egl.api.destroy_surface(self.egl.display, self.surface);
        // Rust drops the native window only after this EGL surface is destroyed.
    }
}

impl Window {
    /// Resize an ordinary desktop window without recreating its GL context.
    pub fn resize(&self, width: u32, height: u32) -> Result<()> {
        if let Some(native) = &self._native {
            native.resize(width.try_into()?, height.try_into()?, 0, 0);
        }
        Ok(())
    }
}
impl Drop for EglState {
    fn drop(&mut self) {
        let _ = self.api.make_current(self.display, None, None, None);
        if let Some(surface) = self.preparation_surface {
            let _ = self.api.destroy_surface(self.display, surface);
        }
        if let Some(context) = self.context {
            let _ = self.api.destroy_context(self.display, context);
        }
        let _ = self.api.terminate(self.display);
    }
}

impl Graphics {
    /// Prepare shaders without a Wayland window or any screenshot pixels.
    pub fn new(connection: &Connection, output_count: usize) -> Result<Self> {
        Self::connect(Some(connection), output_count, || {})
    }
    pub fn x11(output_count: usize) -> Result<Self> {
        Self::connect(None, output_count, || {})
    }
    pub fn for_editor(connection: &Connection, on_display_ready: impl FnOnce()) -> Result<Self> {
        Self::connect(Some(connection), 1, on_display_ready)
    }
    fn connect(
        connection: Option<&Connection>,
        output_count: usize,
        on_display_ready: impl FnOnce(),
    ) -> Result<Self> {
        // SAFETY: load the installed EGL implementation; the instance owns its library.
        let api = unsafe { egl::DynamicInstance::<egl::EGL1_4>::load_required()? };
        // Never let EGL_PLATFORM or a vendor's default reinterpret wl_display
        // as another platform's native pointer.
        let (platform, display) = Platform::connect(&api, connection)?;
        api.initialize(display)
            .map_err(|e| format!("eglInitialize: {e}"))?;
        let mut state = EglState {
            api,
            platform,
            display,
            context: None,
            preparation_surface: None,
            _connection: connection.cloned(),
        };
        on_display_ready();
        state.api.bind_api(egl::OPENGL_ES_API)?;
        let extensions = state
            .api
            .query_string(Some(display), egl::EXTENSIONS)?
            .to_str()?;
        let supports = |name| extensions.split_ascii_whitespace().any(|e| e == name);
        let surfaceless = supports("EGL_KHR_surfaceless_context");
        let buffer_age = supports("EGL_EXT_buffer_age");
        let surface_bits = egl::WINDOW_BIT | if surfaceless { 0 } else { egl::PBUFFER_BIT };
        let swap_damage = if supports("EGL_KHR_swap_buffers_with_damage") {
            state
                .api
                .get_proc_address("eglSwapBuffersWithDamageKHR")
                .map(|f| {
                    // SAFETY: the advertised KHR extension defines this ABI.
                    unsafe { std::mem::transmute::<_, SwapDamage>(f) }
                })
        } else {
            None
        };
        let config = state
            .api
            .choose_first_config(
                display,
                &[
                    egl::SURFACE_TYPE,
                    surface_bits,
                    egl::RENDERABLE_TYPE,
                    egl::OPENGL_ES2_BIT,
                    egl::RED_SIZE,
                    8,
                    egl::GREEN_SIZE,
                    8,
                    egl::BLUE_SIZE,
                    8,
                    egl::ALPHA_SIZE,
                    if connection.is_some() { 8 } else { 0 },
                    egl::NONE,
                ],
            )?
            .ok_or("No EGL window configuration")?;
        let context = state
            .api
            .create_context(
                display,
                config,
                None,
                &[egl::CONTEXT_CLIENT_VERSION, 2, egl::NONE],
            )
            .map_err(|e| format!("eglCreateContext: {e}"))?;
        state.context = Some(context);
        if !surfaceless {
            state.preparation_surface = Some(state.api.create_pbuffer_surface(
                display,
                config,
                &[egl::WIDTH, 1, egl::HEIGHT, 1, egl::NONE],
            )?);
        }
        state
            .api
            .make_current(
                display,
                state.preparation_surface,
                state.preparation_surface,
                Some(context),
            )
            .map_err(|e| format!("eglMakeCurrent (offscreen): {e}"))?;
        let state = Rc::new(state);
        // SAFETY: functions belong to the retained EGL library. GL methods are used
        // only after make_current, on this thread, while context/display remain alive.
        let gl = Arc::new(unsafe {
            glow::Context::from_loader_function(|name| {
                state
                    .api
                    .get_proc_address(name)
                    .map_or(std::ptr::null(), |f| f as *const c_void)
            })
        });
        let mut graphics = Self {
            blur: Default::default(),
            egl: state,
            config,
            gl,
            swap_damage,
            software: false,
            buffer_age,
            prepared_painters: Vec::new(),
        };
        let renderer = graphics.renderer().to_ascii_lowercase();
        graphics.software = ["llvmpipe", "softpipe", "swrast", "software rasterizer"]
            .iter()
            .any(|name| renderer.contains(name));
        for _ in 0..output_count {
            let painter = egui_glow::Painter::new(graphics.gl.clone(), "", None, false)?;
            graphics.prepared_painters.push(painter);
        }
        Ok(graphics)
    }

    /// Newly appeared outputs can still create a painter after bootstrap.
    pub fn painter(&mut self) -> Result<egui_glow::Painter> {
        if let Some(painter) = self.prepared_painters.pop() {
            Ok(painter)
        } else {
            Ok(egui_glow::Painter::new(self.gl.clone(), "", None, false)?)
        }
    }

    pub fn window(&self, surface: &WlSurface, width: u32, height: u32) -> Result<Window> {
        let native = WlEglSurface::new(surface.id(), width.try_into()?, height.try_into()?)?;
        let surface = self.egl.platform.window(
            &self.egl.api,
            self.egl.display,
            self.config,
            native.ptr().cast_mut().cast(),
        )?;
        Ok(Window {
            surface,
            egl: self.egl.clone(),
            _native: Some(native),
        })
    }

    pub fn x11_window(&self, id: u32) -> Result<Window> {
        if self.egl._connection.is_some() {
            return Err("Expected an X11 EGL display".into());
        }
        // EGL_KHR_platform_x11 takes a pointer to the native Xlib Window
        // (unsigned long), unlike the legacy eglCreateWindowSurface ABI.
        let mut xid = std::ffi::c_ulong::from(id);
        let surface = self.egl.platform.window(
            &self.egl.api,
            self.egl.display,
            self.config,
            std::ptr::from_mut(&mut xid).cast(),
        )?;
        Ok(Window {
            surface,
            egl: self.egl.clone(),
            _native: None,
        })
    }
    pub fn current(&self, window: &Window) -> Result<()> {
        self.egl.api.make_current(
            self.egl.display,
            Some(window.surface),
            Some(window.surface),
            self.egl.context,
        )?;
        self.egl.api.swap_interval(self.egl.display, 0)?;
        Ok(())
    }

    pub fn flush_draw(&self) {
        // SAFETY: the current context owns the draw commands. Submit before
        // selecting a different output's back buffer on this shared context.
        unsafe {
            self.gl.flush();
        }
    }

    /// Upload immutable straight-alpha RGBA without a second CPU image allocation.
    pub fn upload(
        &self,
        width: u32,
        height: u32,
        pixels: &[u8],
        known_opaque: bool,
    ) -> Result<glow::Texture> {
        if u64::from(width) * u64::from(height) * 4 != pixels.len() as u64 {
            return Err("invalid texture dimensions".into());
        }
        // Native egui textures contain premultiplied channels. Opaque screenshots
        // retain the direct-upload path; alpha-bearing imports need conversion.
        let mut premultiplied = if !known_opaque && pixels.chunks_exact(4).any(|p| p[3] != 255) {
            let mut converted = cookie_cutter_shared_memory::FrameBuilder::new(pixels.len())?;
            for (source, target) in pixels
                .chunks_exact(4)
                .zip(converted.as_mut_slice().chunks_exact_mut(4))
            {
                let alpha = u32::from(source[3]);
                for channel in 0..3 {
                    target[channel] = ((u32::from(source[channel]) * alpha + 127) / 255) as u8;
                }
                target[3] = source[3];
            }
            Some(converted)
        } else {
            None
        };
        let pixels = premultiplied
            .as_mut()
            .map_or(pixels, |buffer| buffer.as_mut_slice());
        // SAFETY: the caller has made this context current; GL reads exactly the
        // validated RGBA slice during tex_image_2d and does not retain its pointer.
        unsafe {
            let limit = self.gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE);
            if width > limit as u32 || height > limit as u32 {
                return Err("source exceeds GPU texture size limit".into());
            }
            let texture = self.gl.create_texture()?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                width as i32,
                height as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(Some(pixels)),
            );
            self.gl.bind_texture(glow::TEXTURE_2D, None);
            Ok(texture)
        }
    }

    /// Draw into a bounded framebuffer and return raw pixels for export placement.
    pub fn offscreen(
        &self,
        size: [u32; 2],
        paint: impl FnOnce() -> Result<()>,
    ) -> Result<Readback> {
        // SAFETY: a live current context owns every temporary GL object. All
        // readback buffers are sized from the checked RGBA length; cleanup runs
        // on both successful painting and errors before the context can change.
        unsafe {
            let maximum = self.gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) as u32;
            if size.contains(&0) || size.iter().any(|n| *n > maximum) {
                return Err("invalid framebuffer size".into());
            }
            let length = (size[0] as usize)
                .checked_mul(size[1] as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or("framebuffer overflow")?;
            let texture = self.gl.create_texture()?;
            self.gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::NEAREST as i32,
            );
            self.gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::NEAREST as i32,
            );
            self.gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::RGBA as i32,
                size[0] as i32,
                size[1] as i32,
                0,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelUnpackData::Slice(None),
            );
            let framebuffer = match self.gl.create_framebuffer() {
                Ok(fbo) => fbo,
                Err(error) => {
                    self.gl.delete_texture(texture);
                    return Err(error.into());
                }
            };
            self.gl
                .bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            self.gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            let result = (|| {
                if self.gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE
                {
                    return Err("incomplete export framebuffer".into());
                }
                self.gl.disable(glow::SCISSOR_TEST);
                self.gl.clear_color(0., 0., 0., 0.);
                self.gl.clear(glow::COLOR_BUFFER_BIT);
                paint()?;
                let mut pixels = vec![0_u8; length];
                self.gl.pixel_store_i32(glow::PACK_ALIGNMENT, 1);
                self.gl.read_pixels(
                    0,
                    0,
                    size[0] as i32,
                    size[1] as i32,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixels)),
                );
                Readback::new(pixels, size)
            })();
            self.gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            self.gl.bind_texture(glow::TEXTURE_2D, None);
            self.gl.delete_framebuffer(framebuffer);
            self.gl.delete_texture(texture);
            result
        }
    }

    pub fn renderer(&self) -> String {
        // SAFETY: caller made the context current.
        unsafe { self.gl.get_parameter_string(glow::RENDERER) }
    }

    /// Only query the current draw surface. Unknown contents require a full repaint.
    pub fn buffer_age(&self, window: &Window) -> usize {
        const EGL_BUFFER_AGE_EXT: i32 = 0x313D;
        if !self.buffer_age {
            return 0;
        }
        self.egl
            .api
            .query_surface(self.egl.display, window.surface, EGL_BUFFER_AGE_EXT)
            .ok()
            .and_then(|age| usize::try_from(age).ok())
            .unwrap_or(0)
    }

    pub fn swap_damage(&self, window: &Window, rects: &[[i32; 4]]) -> Result<()> {
        let Some(swap) = self.swap_damage else {
            return self.swap(window);
        };
        self.current(window)?;
        // SAFETY: rects is a contiguous array of four EGLints per damage
        // rectangle, in bottom-left surface pixels, alive throughout the call.
        if unsafe {
            swap(
                self.egl.display.as_ptr(),
                window.surface.as_ptr(),
                rects.as_ptr().cast(),
                rects.len().try_into()?,
            )
        } == egl::FALSE
        {
            return Err(format!(
                "eglSwapBuffersWithDamageKHR: {:?}",
                self.egl.api.get_error()
            )
            .into());
        }
        Ok(())
    }

    pub fn swap(&self, window: &Window) -> Result<()> {
        self.current(window)?;
        self.egl
            .api
            .swap_buffers(self.egl.display, window.surface)
            .map_err(|e| format!("EGL swap_buffers: {e}"))?;
        Ok(())
    }

    pub fn destroy_window(&self, window: Window) {
        drop(window);
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        // Includes cancellation before bootstrap and painters for unused outputs.
        // No window needs to survive to release these GL objects.
        if self
            .egl
            .api
            .make_current(
                self.egl.display,
                self.egl.preparation_surface,
                self.egl.preparation_surface,
                self.egl.context,
            )
            .is_ok()
        {
            self.blur.destroy(&self.gl);
            for painter in &mut self.prepared_painters {
                painter.destroy();
            }
        }
    }
}
