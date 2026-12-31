//! Capture-local CPU blur preparation. Textures are installed by the UI thread.
use super::*;
use cookie_cutter_core::ImageMemoryReservation;

pub struct BlurTarget<'a> {
    pub content: &'a mut Content,
    pub source: &'a SourceFrame,
    pub document: Rect<GlobalLogical>,
    pub scale: f64,
}

#[derive(PartialEq)]
struct Key {
    source: (usize, u32, u32),
    document: Rect<GlobalLogical>,
    scale: f64,
    objects: Vec<SceneObject>,
    radius: u32,
}

pub(super) struct PreparedBlur {
    key: Key,
    image: cookie_cutter_render::Image,
    memory: ImageMemoryReservation,
}

impl PreparedBlur {
    pub(super) fn matches(&self, base: &ScreenshotBase, radius: u32) -> bool {
        self.key.source == base.source_identity
            && self.key.document == base.document
            && self.key.scale == base.scale
            && self.key.objects == base.objects
            && self.key.radius == radius
    }

    pub(super) fn into_pixels(self) -> (cookie_cutter_render::Image, ImageMemoryReservation) {
        (self.image, self.memory)
    }
}

pub fn prepare_parallel_blurs<'a>(
    targets: impl Iterator<Item = (BlurTarget<'a>, &'a egui::Context)>,
    objects: &[SceneObject],
) -> Result<()> {
    if !objects.iter().any(|o| {
        o.visible
            && matches!(o.payload, SceneObjectPayload::BlurHighlight { radius, .. } if radius > 0.)
    }) {
        return Ok(());
    }
    let mut targets: Vec<_> = targets.collect();
    if targets.len() < 2 {
        return Ok(());
    }
    prepare(
        targets.iter_mut().map(|(target, _)| BlurTarget {
            content: target.content,
            source: target.source,
            document: target.document,
            scale: target.scale,
        }),
        objects,
        || {
            std::thread::available_parallelism()
                .map_or(1, |n| n.get())
                .min(4)
        },
    );
    if targets
        .iter()
        .any(|(target, _)| target.content.prepared_blur.is_some())
    {
        finish_preparation(&mut targets, objects)?;
    }
    Ok(())
}

struct Input<'a> {
    key: Key,
    image: std::borrow::Cow<'a, cookie_cutter_render::Image>,
}

struct Request<'a> {
    index: usize,
    input: Input<'a>,
    output: Option<cookie_cutter_render::Image>,
    retained: ImageMemoryReservation,
    _scratch: ImageMemoryReservation,
}

fn input<'a>(
    target: &'a BlurTarget<'_>,
    objects: &[SceneObject],
    radius: f64,
) -> Option<Input<'a>> {
    let BlurTarget {
        content,
        source,
        document,
        scale,
    } = target;
    if !scale.is_finite() || *scale <= 0. || *scale * 120. > f64::from(u32::MAX) {
        return None;
    }
    let source_identity = (
        source.pixels.as_ref().as_ptr() as usize,
        source.width,
        source.height,
    );
    let base_objects = || privacy_objects(objects, *document, content.native_preview);
    let base = content.screenshot_base.as_ref();
    if let Some(base) = base {
        // Rebuilding a privacy base can release a different amount of memory
        // on each monitor. Preserve its existing serial allocation order.
        if base.source_identity != source_identity
            || base.document != *document
            || base.scale != *scale
            || !base.objects.iter().eq(base_objects())
        {
            return None;
        }
    } else if base_objects().next().is_some() {
        return None;
    }
    let flattened = base.and_then(|base| base.original_image.as_ref());
    let radius =
        spotlight_blur_radius(radius, source, *document, *scale, flattened.is_some()).ok()?;
    if base.is_some_and(|base| base.blur_radius == radius && base.blurred.is_some()) {
        return None;
    }
    let key = Key {
        source: source_identity,
        document: *document,
        scale: *scale,
        objects: base_objects().cloned().collect(),
        radius,
    };
    if content
        .prepared_blur
        .as_ref()
        .is_some_and(|prepared| prepared.key == key)
    {
        return None;
    }
    let image = if let Some(image) = flattened {
        std::borrow::Cow::Borrowed(image)
    } else {
        std::borrow::Cow::Owned(shared_image(source).ok()?)
    };
    Some(Input { key, image })
}

/// All pixel storage and scratch are leased before starting any worker. A
/// failed lease or worker leaves Content and its texture queues unchanged.
fn prepare<'a>(
    targets: impl Iterator<Item = BlurTarget<'a>>,
    objects: &[SceneObject],
    workers: impl FnOnce() -> usize,
) {
    let radius = objects
        .iter()
        .filter(|o| o.visible)
        .filter_map(|o| {
            if let SceneObjectPayload::BlurHighlight { radius, .. } = o.payload {
                Some(radius)
            } else {
                None
            }
        })
        .fold(0_f64, f64::max);
    if radius <= 0. {
        return;
    }
    let mut targets: Vec<_> = targets.collect();
    let inputs: Vec<_> = targets
        .iter()
        .enumerate()
        .filter_map(|(index, target)| input(target, objects, radius).map(|input| (index, input)))
        .collect();
    if inputs.len() < 2 {
        return;
    }
    let workers = workers();
    if workers < 2 {
        return;
    }
    let Some(mut requests) = (|| -> Option<Vec<Request<'_>>> {
        let mut requests = Vec::with_capacity(inputs.len());
        for (index, input) in inputs {
            let bytes = u64::from(input.image.width())
                .checked_mul(u64::from(input.image.height()))?
                .checked_mul(4)?;
            let mapped = cookie_cutter_core::protected_mapping_allocation_bytes(bytes)?;
            let budget = &targets[index].content.budget;
            // While installing, the protected result and queued ColorImage
            // overlap. Later the same lease covers the queued image and GPU.
            let retained = budget.try_reserve(mapped.checked_add(bytes)?).ok()?;
            let scratch = budget
                .try_reserve(
                    mapped
                        .checked_mul(2)?
                        .checked_add(u64::from(input.image.width()) * 64)?,
                )
                .ok()?;
            requests.push(Request {
                index,
                input,
                output: None,
                retained,
                _scratch: scratch,
            });
        }
        Some(requests)
    })() else {
        return;
    };
    let chunk_size = requests.len().div_ceil(workers.min(requests.len()));
    let complete = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        let mut complete = true;
        for (index, chunk) in requests.chunks_mut(chunk_size).enumerate() {
            match std::thread::Builder::new()
                .name(format!("cookie-cutter-blur-{index}"))
                .spawn_scoped(scope, move || {
                    for request in chunk {
                        request.output =
                            Some(cookie_cutter_render::blur_highlight_image_cancellable(
                                &request.input.image,
                                request.input.key.radius,
                                &std::sync::atomic::AtomicBool::new(false),
                            )?);
                    }
                    Ok::<_, cookie_cutter_render::RenderError>(())
                }) {
                Ok(handle) => handles.push(handle),
                Err(_) => {
                    complete = false;
                    break;
                }
            }
        }
        // Join even after an error; no worker or borrowed source survives this
        // call. The unmodified serial path handles an unsuccessful batch.
        for handle in handles {
            complete &= matches!(handle.join(), Ok(Ok(())));
        }
        complete
    });
    if !complete {
        return;
    }
    let prepared: Option<Vec<_>> = requests
        .into_iter()
        .map(|request| {
            Some((
                request.index,
                PreparedBlur {
                    key: request.input.key,
                    image: request.output?,
                    memory: request.retained,
                },
            ))
        })
        .collect();
    if let Some(prepared) = prepared {
        for (index, prepared) in prepared {
            targets[index].content.prepared_blur = Some(prepared);
        }
    }
}

// A direct allocation produces MemoryError. The render and export layers
// translate the same limit into CoreError before it reaches this boundary.
fn is_image_memory_limit(error: &(dyn std::error::Error + 'static)) -> bool {
    use cookie_cutter_core::{CoreError, MemoryError};
    matches!(
        error.downcast_ref::<MemoryError>(),
        Some(MemoryError::ResourceLimit {
            resource: "image_memory_bytes",
            ..
        })
    ) || matches!(
        error.downcast_ref::<CoreError>(),
        Some(CoreError::ResourceLimit {
            resource: "image_memory_bytes",
            ..
        })
    )
}

fn finish_preparation(
    targets: &mut [(BlurTarget<'_>, &egui::Context)],
    objects: &[SceneObject],
) -> Result<()> {
    for index in 0..targets.len() {
        let (target, ctx) = &mut targets[index];
        if let Err(error) =
            target
                .content
                .prepare(ctx, objects, target.source, target.document, target.scale)
        {
            if !is_image_memory_limit(error.as_ref()) {
                return Err(error);
            }
            // Unpublished results are optional. They must not take the scratch
            // headroom needed by an earlier canvas's serial rebuild or tile.
            let mut freed = false;
            for (target, _) in &mut *targets {
                freed |= target.content.prepared_blur.take().is_some();
            }
            if !freed {
                return Err(error);
            }
            let (target, ctx) = &mut targets[index];
            target
                .content
                .prepare(ctx, objects, target.source, target.document, target.scale)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cookie_cutter_core::ImageMemoryBudget;
    use cookie_cutter_shared_memory::{SharedPixels, seal_pixels};

    const WIDTH: u32 = 256;
    const HEIGHT: u32 = 128;
    const BYTES: u64 = WIDTH as u64 * HEIGHT as u64 * 4;

    fn source(seed: u32, known_opaque: bool) -> SourceFrame {
        let pixels: Vec<_> = (0..WIDTH * HEIGHT)
            .flat_map(|i| {
                [
                    (i * seed * 17 % 256) as u8,
                    (i * seed * 31 % 256) as u8,
                    (i * seed * 43 % 256) as u8,
                    if known_opaque {
                        255
                    } else {
                        [0, 1, 127, 255][i as usize % 4]
                    },
                ]
            })
            .collect();
        SourceFrame {
            output_name: format!("test-{seed}"),
            width: WIDTH,
            height: HEIGHT,
            known_opaque,
            pixels: SharedPixels::from_fd(
                seal_pixels(&pixels).unwrap(),
                pixels.len(),
                pixels.len(),
            )
            .unwrap(),
        }
    }

    fn objects(radius: f64) -> Vec<SceneObject> {
        vec![
            SceneObject::new(
                Affine::new(1., 0., 0., 1., 24., 24.),
                Rect::from_xywh(0., 0., 64., 40.).unwrap(),
                SceneObjectPayload::BlurHighlight {
                    radius,
                    corner_radius: 0.,
                },
            )
            .unwrap(),
        ]
    }

    fn pixels(content: &Content, ctx: &egui::Context) -> Vec<Color32> {
        let id = content
            .screenshot_base
            .as_ref()
            .unwrap()
            .blurred
            .as_ref()
            .unwrap()
            .id();
        let (_, delta) = ctx
            .tex_manager()
            .write()
            .take_delta()
            .set
            .into_iter()
            .find(|(texture, _)| *texture == id)
            .unwrap();
        let egui::ImageData::Color(image) = delta.image;
        image.pixels.clone()
    }

    fn target<'a>(
        content: &'a mut Content,
        source: &'a SourceFrame,
        origin: f64,
        scale: f64,
    ) -> BlurTarget<'a> {
        BlurTarget {
            content,
            source,
            document: Rect::from_xywh(
                origin,
                0.,
                f64::from(WIDTH) / scale,
                f64::from(HEIGHT) / scale,
            )
            .unwrap(),
            scale,
        }
    }

    #[test]
    fn prepared_blurs_need_no_filter_scratch_when_the_ui_installs_them() {
        let budget = ImageMemoryBudget::new(16 * BYTES);
        let mut content = [Content::new(budget.clone()), Content::new(budget.clone())];
        let frames = [source(1, true), source(2, false)];
        let objects = objects(3.);
        prepare(
            content
                .iter_mut()
                .zip(&frames)
                .map(|(c, s)| target(c, s, 0., 1.)),
            &objects,
            || 2,
        );
        // Only the prepared images, queued textures and small mask geometry fit.
        // Re-running either whole-image filter would exceed this limit.
        budget.try_set_limit(budget.in_use() + BYTES).unwrap();
        for (content, frame) in content.iter_mut().zip(&frames) {
            let ctx = egui::Context::default();
            let doc = Rect::from_xywh(0., 0., f64::from(WIDTH), f64::from(HEIGHT)).unwrap();
            content.prepare(&ctx, &objects, frame, doc, 1.).unwrap();
            assert!(!pixels(content, &ctx).is_empty());
        }
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn an_unaffordable_batch_leaves_the_serial_path_available() {
        let budget = ImageMemoryBudget::new(7 * BYTES);
        let mut content = [Content::new(budget.clone()), Content::new(budget.clone())];
        let frames = [source(1, true), source(3, false)];
        let objects = objects(3.);
        prepare(
            content
                .iter_mut()
                .zip(&frames)
                .map(|(c, s)| target(c, s, 0., 1.)),
            &objects,
            || 2,
        );
        assert_eq!(
            budget.in_use(),
            0,
            "failed batch retained scratch or unpublished pixels"
        );
        for (content, frame) in content.iter_mut().zip(&frames) {
            assert!(content.prepared_blur.is_none());
            content
                .prepare(
                    &egui::Context::default(),
                    &objects,
                    frame,
                    Rect::from_xywh(0., 0., f64::from(WIDTH), f64::from(HEIGHT)).unwrap(),
                    1.,
                )
                .unwrap();
        }
        assert!(budget.high_water() <= budget.limit());
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn prepared_blur_uploads_match_serial_with_alpha_fractional_scale_and_negative_origins() {
        for scale in [1., 1.25, 1.5, 2.] {
            let budget = ImageMemoryBudget::new(32 * BYTES);
            let mut content = [Content::new(budget.clone()), Content::new(budget.clone())];
            let frames = [source(2, true), source(5, false)];
            let objects = objects(3.2);
            prepare(
                content
                    .iter_mut()
                    .zip(&frames)
                    .enumerate()
                    .map(|(i, (c, s))| target(c, s, -(i as f64) * 256., scale)),
                &objects,
                || 2,
            );
            for (i, (content, frame)) in content.iter_mut().zip(&frames).enumerate() {
                let doc = Rect::from_xywh(
                    -(i as f64) * 256.,
                    0.,
                    f64::from(WIDTH) / scale,
                    f64::from(HEIGHT) / scale,
                )
                .unwrap();
                let mut serial = Content::new(ImageMemoryBudget::new(16 * BYTES));
                let ctx = egui::Context::default();
                let serial_ctx = egui::Context::default();
                content.prepare(&ctx, &objects, frame, doc, scale).unwrap();
                serial
                    .prepare(&serial_ctx, &objects, frame, doc, scale)
                    .unwrap();
                assert_eq!(pixels(content, &ctx), pixels(&serial, &serial_ctx));
                assert!(content.prepared_blur.is_none());
                // Moving the clear area must reuse the installed blur texture.
                let mut moved = objects.clone();
                moved[0].transform.tx += 8.;
                content.prepare(&ctx, &moved, frame, doc, scale).unwrap();
                assert!(ctx.tex_manager().write().take_delta().set.is_empty());
            }
            let high_water = budget.high_water();
            prepare(
                content
                    .iter_mut()
                    .zip(&frames)
                    .enumerate()
                    .map(|(i, (c, s))| target(c, s, -(i as f64) * 256., scale)),
                &objects,
                || 2,
            );
            assert!(content.iter().all(|c| c.prepared_blur.is_none()));
            assert_eq!(
                budget.high_water(),
                high_water,
                "cached movement allocated another blur workspace"
            );
            drop(content);
            assert_eq!(budget.in_use(), 0);
        }
    }

    #[test]
    fn changed_source_or_radius_discards_unpublished_blur_pixels() {
        let budget = ImageMemoryBudget::new(32 * BYTES);
        let mut content = [Content::new(budget.clone()), Content::new(budget.clone())];
        let frames = [source(1, true), source(2, false)];
        let initial = objects(3.);
        prepare(
            content
                .iter_mut()
                .zip(&frames)
                .map(|(c, s)| target(c, s, 0., 1.)),
            &initial,
            || 2,
        );
        let replacement = source(7, true);
        let changed = objects(7.);
        let doc = Rect::from_xywh(0., 0., f64::from(WIDTH), f64::from(HEIGHT)).unwrap();
        for (i, content) in content.iter_mut().enumerate() {
            let (scene, source) = if i == 0 {
                (&initial, &replacement)
            } else {
                (&changed, &frames[i])
            };
            let mut serial = Content::new(ImageMemoryBudget::new(16 * BYTES));
            let ctx = egui::Context::default();
            let serial_ctx = egui::Context::default();
            content.prepare(&ctx, scene, source, doc, 1.).unwrap();
            serial.prepare(&serial_ctx, scene, source, doc, 1.).unwrap();
            assert_eq!(pixels(content, &ctx), pixels(&serial, &serial_ctx));
            assert!(content.prepared_blur.is_none());
        }
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn new_privacy_bases_remain_serial_and_cached_bases_prepare_exact_pixels() {
        let budget = ImageMemoryBudget::new(64 * BYTES);
        let mut content = [Content::new(budget.clone()), Content::new(budget.clone())];
        let frames = [source(1, true), source(2, false)];
        let mut scene = objects(3.);
        scene.push(
            SceneObject::new(
                Affine::new(1., 0., 0., 1., 50., 20.),
                Rect::from_xywh(0., 0., 80., 40.).unwrap(),
                SceneObjectPayload::Blur { radius: 4. },
            )
            .unwrap(),
        );
        prepare(
            content
                .iter_mut()
                .zip(&frames)
                .map(|(c, s)| target(c, s, 0., 1.)),
            &scene,
            || 2,
        );
        assert!(content.iter().all(|c| c.prepared_blur.is_none()));
        assert_eq!(budget.in_use(), 0);
        let contexts = [egui::Context::default(), egui::Context::default()];
        let document = Rect::from_xywh(0., 0., f64::from(WIDTH), f64::from(HEIGHT)).unwrap();
        for ((content, source), ctx) in content.iter_mut().zip(&frames).zip(&contexts) {
            content.prepare(ctx, &scene, source, document, 1.).unwrap();
            let _ = pixels(content, ctx);
        }
        scene[0].payload = SceneObjectPayload::BlurHighlight {
            radius: 7.,
            corner_radius: 0.,
        };
        prepare(
            content
                .iter_mut()
                .zip(&frames)
                .map(|(c, s)| target(c, s, 0., 1.)),
            &scene,
            || 2,
        );
        assert!(content.iter().all(|c| c.prepared_blur.is_some()));
        for ((content, source), ctx) in content.iter_mut().zip(&frames).zip(&contexts) {
            let serial_ctx = egui::Context::default();
            let mut serial = Content::new(ImageMemoryBudget::new(32 * BYTES));
            serial
                .prepare(&serial_ctx, &scene, source, document, 1.)
                .unwrap();
            content.prepare(ctx, &scene, source, document, 1.).unwrap();
            assert_eq!(pixels(content, ctx), pixels(&serial, &serial_ctx));
        }
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn one_worker_keeps_the_original_serial_path() {
        let budget = ImageMemoryBudget::new(7 * BYTES);
        let mut content = [Content::new(budget.clone()), Content::new(budget.clone())];
        let frames = [source(1, true), source(3, false)];
        let objects = objects(3.);
        prepare(
            content
                .iter_mut()
                .zip(&frames)
                .map(|(c, s)| target(c, s, 0., 1.)),
            &objects,
            || 1,
        );
        assert_eq!(budget.in_use(), 0);
        assert!(content.iter().all(|c| c.prepared_blur.is_none()));
        for (content, source) in content.iter_mut().zip(&frames) {
            content
                .prepare(
                    &egui::Context::default(),
                    &objects,
                    source,
                    Rect::from_xywh(0., 0., f64::from(WIDTH), f64::from(HEIGHT)).unwrap(),
                    1.,
                )
                .unwrap();
        }
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }

    #[test]
    fn only_image_limits_allow_discarding_prepared_blurs() {
        use cookie_cutter_core::{CoreError, MemoryError};
        let error = MemoryError::ResourceLimit {
            resource: "image_memory_bytes",
            required: 2,
            limit: 1,
        };
        assert!(is_image_memory_limit(&error));
        assert!(is_image_memory_limit(&CoreError::from(error)));
        assert!(!is_image_memory_limit(&CoreError::ResourceLimit {
            resource: "document_objects",
            required: 2,
            limit: 1,
        }));
        assert!(!is_image_memory_limit(&MemoryError::InvalidCommand(
            "invalid lease"
        )));
    }

    #[test]
    fn prepared_later_canvases_preserve_an_earlier_serial_rebuilds_headroom() {
        let budget = ImageMemoryBudget::new(20 * BYTES);
        let mut content = std::array::from_fn::<_, 3, _>(|_| Content::new(budget.clone()));
        let frames = [source(1, true), source(2, false), source(3, true)];
        let contexts = std::array::from_fn::<_, 3, _>(|_| egui::Context::default());
        let mut scene = objects(3.);
        scene.push(
            SceneObject::new(
                Affine::new(1., 0., 0., 1., 50., 20.),
                Rect::from_xywh(0., 0., 80., 40.).unwrap(),
                SceneObjectPayload::Blur { radius: 4. },
            )
            .unwrap(),
        );
        let doc = Rect::from_xywh(0., 0., f64::from(WIDTH), f64::from(HEIGHT)).unwrap();
        for i in 1..3 {
            content[i]
                .prepare(&contexts[i], &scene, &frames[i], doc, 1.)
                .unwrap();
        }
        scene[0].payload = SceneObjectPayload::BlurHighlight {
            radius: 7.,
            corner_radius: 0.,
        };
        prepare(
            content
                .iter_mut()
                .zip(&frames)
                .map(|(c, s)| target(c, s, 0., 1.)),
            &scene,
            || 2,
        );
        assert!(content[0].prepared_blur.is_none());
        assert!(content[1..].iter().all(|c| c.prepared_blur.is_some()));
        finish_preparation(
            &mut content
                .iter_mut()
                .zip(&frames)
                .zip(&contexts)
                .map(|((c, s), ctx)| (target(c, s, 0., 1.), ctx))
                .collect::<Vec<_>>(),
            &scene,
        )
        .unwrap();
        for ((content, frame), ctx) in content.iter().zip(&frames).zip(&contexts) {
            let serial_ctx = egui::Context::default();
            let mut serial = Content::new(ImageMemoryBudget::new(20 * BYTES));
            serial.prepare(&serial_ctx, &scene, frame, doc, 1.).unwrap();
            assert_eq!(pixels(content, ctx), pixels(&serial, &serial_ctx));
        }
        assert!(budget.high_water() <= budget.limit());
        drop(content);
        assert_eq!(budget.in_use(), 0);
    }
}
