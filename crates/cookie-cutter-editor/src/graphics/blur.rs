//! Separable Blur Highlight for captures and filtered screenshots.
//! Both passes use the renderer's integer taps and round at the same points.
use super::*;
use std::cell::Cell;

const VERTEX: &str = r#"#version 300 es
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}"#;

const FRAGMENT: &str = r#"#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D input_image;
uniform highp sampler2D original_image;
uniform ivec2 axis;
uniform int radius;
uniform uint weight[97];
uniform uint divisor;
out vec4 result;

uvec4 sample_at(ivec2 p) {
    if (any(lessThan(p, ivec2(0))) || any(greaterThanEqual(p, textureSize(input_image,0))))
        return uvec4(0);
    return uvec4(texelFetch(input_image, p, 0) * 255.0 + 0.5);
}

void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    uvec4 sum = weight[0] * sample_at(p);
    for (int i=1; i<=radius; ++i) {
        sum += weight[i] * (sample_at(p - i * axis) + sample_at(p + i * axis));
    }
    uvec4 c = (sum + divisor / 2u) / divisor;
    if (axis.y != 0) {
        // Match the CPU blur, then restore the source alpha and convert
        // back to egui premultiplied RGBA, including partial edge blocks.
        c.rgb = c.a == 0u ? uvec3(0) : min((c.rgb * 255u + c.a / 2u) / c.a, uvec3(255));
        c.a = uint(texelFetch(original_image, p, 0).a * 255.0 + 0.5);
        c.rgb = (c.rgb * c.a + 127u) / 255u;
    }
    result = vec4(c) / 255.0;
}"#;

#[derive(Default)]
pub(super) struct Blur {
    program: Cell<Option<glow::Program>>,
    failed: Cell<bool>,
}

impl Blur {
    pub(super) fn destroy(&self, gl: &glow::Context) {
        if let Some(program) = self.program.take() {
            // SAFETY: Graphics has made the owning context current for teardown.
            unsafe {
                gl.delete_program(program);
            }
        }
    }

    fn program(&self, gl: &glow::Context) -> Result<glow::Program> {
        if let Some(program) = self.program.get() {
            return Ok(program);
        }
        // SAFETY: called only during the editor paint pass on the owning thread.
        unsafe {
            let program = gl.create_program()?;
            let build = (|| -> Result<()> {
                for (kind, code) in [
                    (glow::VERTEX_SHADER, VERTEX),
                    (glow::FRAGMENT_SHADER, FRAGMENT),
                ] {
                    let shader = gl.create_shader(kind)?;
                    gl.shader_source(shader, code);
                    gl.compile_shader(shader);
                    if !gl.get_shader_compile_status(shader) {
                        let error = gl.get_shader_info_log(shader);
                        gl.delete_shader(shader);
                        return Err(error.into());
                    }
                    gl.attach_shader(program, shader);
                    gl.delete_shader(shader);
                }
                gl.link_program(program);
                if !gl.get_program_link_status(program) {
                    return Err(gl.get_program_info_log(program).into());
                }
                Ok(())
            })();
            if let Err(error) = build {
                gl.delete_program(program);
                return Err(error);
            }
            self.program.set(Some(program));
            Ok(program)
        }
    }
}

impl Graphics {
    pub fn supports_blur(&self) -> bool {
        !self.software && self.gl.version().major >= 3 && !self.blur.failed.get()
    }

    pub fn blur_image(
        &self,
        image: &cookie_cutter_render::Image,
        radius: u32,
    ) -> Option<glow::Texture> {
        let size = [image.width(), image.height()];
        let input = self.upload(size[0], size[1], image.as_rgba(), false).ok()?;
        let result = self.blur_texture(input, size, radius);
        // SAFETY: this temporary input belongs to the current context and
        // draw_blur always produces a separate output texture.
        unsafe { self.gl.delete_texture(input) };
        result
    }

    pub fn blur_texture(
        &self,
        source: glow::Texture,
        size: [u32; 2],
        radius: u32,
    ) -> Option<glow::Texture> {
        if !self.supports_blur() || !(1..=96).contains(&radius) {
            return None;
        }
        match self.draw_blur(source, size, radius) {
            Ok(texture) => Some(texture),
            Err(error) => {
                self.blur.failed.set(true);
                eprintln!("Cookie Cutter: GPU blur unavailable, using CPU: {error}");
                None
            }
        }
    }

    fn draw_blur(
        &self,
        source: glow::Texture,
        [w, h]: [u32; 2],
        radius: u32,
    ) -> Result<glow::Texture> {
        let kernel = cookie_cutter_render::BlurKernel::new(radius)?.weights();
        // At radius 96 even the full sum times 255 fits in 32 bits.
        let divisor = u32::try_from(kernel.iter().sum::<u64>())?;
        let weights: Vec<_> = kernel[radius as usize..]
            .iter()
            .map(|&v| v as u32)
            .collect();
        let gl = &self.gl;
        let program = self.blur.program(gl)?;
        // SAFETY: the caller has made this capture's context current. The
        // source texture was uploaded in that context and is never a target.
        // egui establishes its own viewport, scissor and blend state next.
        unsafe {
            let fbo = gl.create_framebuffer()?;
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
            let dither = gl.is_enabled(glow::DITHER);
            gl.disable(glow::DITHER);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::BLEND);
            gl.disable(glow::CULL_FACE);
            gl.viewport(0, 0, w as i32, h as i32);
            gl.use_program(Some(program));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(source));
            gl.active_texture(glow::TEXTURE0);
            let mut textures = Vec::with_capacity(2);
            let draw = (|| -> Result<()> {
                let uniform = |name| {
                    gl.get_uniform_location(program, name)
                        .ok_or("missing blur uniform")
                };
                gl.uniform_1_i32(Some(&uniform("input_image")?), 0);
                gl.uniform_1_i32(Some(&uniform("original_image")?), 1);
                gl.uniform_1_i32(Some(&uniform("radius")?), radius as i32);
                gl.uniform_1_u32(Some(&uniform("divisor")?), divisor);
                gl.uniform_1_u32_slice(Some(&uniform("weight[0]")?), &weights);
                let axis = uniform("axis")?;
                let mut input = source;
                for (x, y) in [(1, 0), (0, 1)] {
                    let texture = gl.create_texture()?;
                    textures.push(texture);
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture));
                    for param in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, param, glow::LINEAR as i32);
                    }
                    for param in [glow::TEXTURE_WRAP_S, glow::TEXTURE_WRAP_T] {
                        gl.tex_parameter_i32(glow::TEXTURE_2D, param, glow::CLAMP_TO_EDGE as i32);
                    }
                    gl.tex_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        glow::RGBA8 as i32,
                        w as i32,
                        h as i32,
                        0,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelUnpackData::Slice(None),
                    );
                    gl.framebuffer_texture_2d(
                        glow::FRAMEBUFFER,
                        glow::COLOR_ATTACHMENT0,
                        glow::TEXTURE_2D,
                        Some(texture),
                        0,
                    );
                    if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE
                    {
                        return Err("incomplete blur framebuffer".into());
                    }
                    gl.bind_texture(glow::TEXTURE_2D, Some(input));
                    gl.uniform_2_i32(Some(&axis), x, y);
                    gl.draw_arrays(glow::TRIANGLES, 0, 3);
                    if gl.get_error() != glow::NO_ERROR {
                        return Err("blur draw failed".into());
                    }
                    input = texture;
                }
                Ok(())
            })();
            gl.use_program(None);
            if dither {
                gl.enable(glow::DITHER);
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            let result = draw.map(|()| textures.pop().unwrap());
            for texture in textures {
                gl.delete_texture(texture);
            }
            result
        }
    }
}
