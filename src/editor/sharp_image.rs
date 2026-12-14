//! Pictures drawn at exactly the size they have on screen.
//!
//! gpui uploads a picture as it is and lets the GPU shrink it, which reads only a few of the
//! pixels behind each screen pixel: text in a screenshot comes out jagged. Here the picture is
//! shrunk with a proper filter on a background thread, then drawn pixel for pixel.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    App, AvailableSpace, Bounds, Corners, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, RenderImage, Style, Window, point, px, size,
};
use image::imageops::FilterType;

/// The pixels of a picture: width, height.
pub(super) type Dims = (u32, u32);

/// Pixels kept for pictures, about 130 MB.
const CACHE_PIXELS: u64 = 32_000_000;
/// While a size keeps changing (a panel is being dragged) the old copy is stretched instead.
const SETTLE: Duration = Duration::from_millis(120);

struct Copy {
    image: Arc<RenderImage>,
    used: Instant,
}

#[derive(Default)]
struct Picture {
    modified: Option<SystemTime>,
    natural: Option<Dims>,
    copies: HashMap<Dims, Copy>,
    /// The size asked for last that isn't there yet, while a thread works on it.
    wanted: Option<Dims>,
    failed: bool,
}

thread_local! {
    static PICTURES: RefCell<HashMap<PathBuf, Picture>> = RefCell::default();
    static SCALE: Cell<f32> = const { Cell::new(1.) };
}

/// Screen pixels per logical pixel, set once a frame: layouts are built where no window is at hand.
pub(super) fn set_scale(scale: f32) {
    SCALE.set(scale.max(0.1));
}

pub(super) fn scale() -> f32 {
    SCALE.get()
}

/// The picture's size, or `None` when it can't be read. Looks at the file's header once.
pub(super) fn dims(path: &Path) -> Option<Dims> {
    PICTURES.with_borrow_mut(|all| {
        let pic = all.entry(path.to_path_buf()).or_default();
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if pic.natural.is_none() || pic.modified != modified {
            pic.modified = modified;
            pic.failed = false;
            pic.natural = image::ImageReader::open(path)
                .ok()
                .and_then(|r| r.with_guessed_format().ok())
                .and_then(|r| r.into_dimensions().ok())
                .filter(|(w, h)| *w > 0 && *h > 0);
        }
        pic.natural.filter(|_| !pic.failed)
    })
}

/// `path` shrunk to `to` (never enlarged: the GPU does that well), in the byte order gpui draws.
fn shrink(path: &Path, to: Dims) -> Option<Arc<RenderImage>> {
    let picture = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let picture = if (picture.width(), picture.height()) == to {
        picture
    } else {
        picture.resize_exact(to.0, to.1, FilterType::Lanczos3)
    };
    let mut pixels = picture.into_rgba8();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
}

/// Draws the picture over `bounds`, or the closest copy there is while the right one is made.
fn paint(path: &Path, bounds: Bounds<Pixels>, corners: Pixels, window: &mut Window, cx: &mut App) {
    let scale = window.scale_factor();
    let on_screen = |v: Pixels| (f32::from(v) * scale).round().max(1.) as u32;
    let shown = (on_screen(bounds.size.width), on_screen(bounds.size.height));
    let (image, work) = PICTURES.with_borrow_mut(|all| {
        let Some(pic) = all.get_mut(path) else { return (None, false) };
        let Some(natural) = pic.natural else { return (None, false) };
        let to = if shown.0 >= natural.0 || shown.1 >= natural.1 { natural } else { shown };
        if let Some(copy) = pic.copies.get_mut(&to) {
            copy.used = Instant::now();
            return (Some(copy.image.clone()), false);
        }
        let idle = pic.wanted.replace(to).is_none() && !pic.failed;
        let near = pic.copies.iter_mut().min_by_key(|(d, _)| d.0.abs_diff(to.0)).map(|(_, copy)| {
            copy.used = Instant::now();
            copy.image.clone()
        });
        (near, idle)
    });
    if work {
        make_copies(path.to_path_buf(), window, cx);
    }
    if let Some(image) = image {
        // A hair under whole pixels: gpui rounds the size up.
        let exact = |v: u32| px((v as f32 - 0.01) / scale);
        let bounds = Bounds::new(bounds.origin, size(exact(shown.0), exact(shown.1)));
        window.paint_image(bounds, Corners::all(corners), image, 0, false).ok();
    }
    drop_unused(window);
}

/// Makes the wanted copy of `path` until the one wanted last is there.
fn make_copies(path: PathBuf, window: &Window, cx: &mut App) {
    let view = window.current_view();
    cx.spawn(async move |cx| {
        loop {
            let wanted = |path: &Path| {
                PICTURES.with_borrow(|all| all.get(path).and_then(|p| Some((p.wanted?, !p.copies.is_empty()))))
            };
            let Some((to, replaces)) = wanted(&path) else { break };
            if replaces {
                cx.background_executor().timer(SETTLE).await;
                if wanted(&path).is_some_and(|(now, _)| now != to) {
                    continue;
                }
            }
            let file = path.clone();
            let image = cx.background_executor().spawn(async move { shrink(&file, to) }).await;
            let done = PICTURES.with_borrow_mut(|all| {
                let Some(pic) = all.get_mut(&path) else { return true };
                match image {
                    Some(image) => {
                        pic.copies.insert(to, Copy { image, used: Instant::now() });
                    }
                    None => pic.failed = true,
                }
                let done = pic.failed || pic.wanted == Some(to);
                if done {
                    pic.wanted = None;
                }
                done
            });
            cx.update(|cx| cx.notify(view)).ok();
            if done {
                break;
            }
        }
    })
    .detach();
}

/// Frees the copies unused for longest once there are too many. Those on screen stay.
fn drop_unused(window: &mut Window) {
    PICTURES.with_borrow_mut(|all| {
        let pixels = |d: &Dims| u64::from(d.0) * u64::from(d.1);
        let mut total: u64 = all.values().flat_map(|p| p.copies.keys()).map(pixels).sum();
        while total > CACHE_PIXELS {
            let copies = all.iter().flat_map(|(path, p)| p.copies.iter().map(move |(d, c)| (c.used, path, *d)));
            let Some((used, path, dims)) = copies.min_by_key(|c| c.0) else { break };
            if used.elapsed() < Duration::from_secs(2) {
                break;
            }
            let path = path.clone();
            if let Some(copy) = all.get_mut(&path).and_then(|p| p.copies.remove(&dims)) {
                window.drop_image(copy.image).ok();
            }
            total -= pixels(&dims);
        }
    });
}

/// How large `natural` is drawn inside `max_w` × `max_h`: whole, in proportion, and at most one
/// picture pixel per screen pixel, so a small picture stays sharp.
pub(super) fn fit(natural: Dims, max_w: f32, max_h: f32, scale: f32) -> (f32, f32) {
    let (w, h) = (natural.0 as f32 / scale, natural.1 as f32 / scale);
    let k = (max_w / w).min(max_h / h).min(1.);
    (w * k, h * k)
}

/// A picture as wide as there is room for, in proportion.
pub(super) struct SharpImage {
    path: PathBuf,
    natural: Dims,
    max_h: f32,
    corners: Pixels,
    /// Fills the box it is in instead.
    fill: bool,
}

/// `path` in the space its parent has, at most `max_h` high. `None` if it can't be read.
pub(super) fn sharp_image(path: &Path, max_h: f32, corners: f32) -> Option<SharpImage> {
    Some(SharpImage { path: path.to_path_buf(), natural: dims(path)?, max_h, corners: px(corners), fill: false })
}

/// `path` stretched over its parent, which must have the picture's proportions.
pub(super) fn sharp_fill(path: &Path) -> Option<SharpImage> {
    Some(SharpImage { fill: true, ..sharp_image(path, 0., 0.)? })
}

impl IntoElement for SharpImage {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for SharpImage {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        if self.fill {
            let full = gpui::relative(1.).into();
            let style = Style { size: size(full, full), ..Style::default() };
            return (window.request_layout(style, [], cx), ());
        }
        let (natural, max_h, scale) = (self.natural, self.max_h, window.scale_factor());
        let id = window.request_measured_layout(Style::default(), move |known, available, _, _| {
            let room = known.width.map(f32::from).unwrap_or(match available.width {
                AvailableSpace::Definite(w) => f32::from(w),
                AvailableSpace::MinContent => 40.,
                AvailableSpace::MaxContent => f32::MAX,
            });
            let (w, h) = fit(natural, room.max(1.), max_h, scale);
            size(px(w), px(h))
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        // A stretched box would distort the picture: keep its proportions, centered.
        let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
        let k = (bw / self.natural.0 as f32).min(bh / self.natural.1 as f32);
        let (w, h) = (self.natural.0 as f32 * k, self.natural.1 as f32 * k);
        let origin = bounds.origin + point(px((bw - w) / 2.), px((bh - h) / 2.));
        let bounds = Bounds::new(origin, size(px(w), px(h)));
        if window.content_mask().bounds.intersects(&bounds) {
            paint(&self.path, bounds, self.corners, window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_fits_whole_and_is_never_blown_up() {
        assert_eq!(fit((1600, 800), 400., 320., 1.), (400., 200.));
        assert_eq!(fit((800, 1600), 400., 320., 1.), (160., 320.));
        assert_eq!(fit((100, 50), 400., 320., 1.), (100., 50.));
        // On a 2x screen a picture pixel is half a logical one.
        assert_eq!(fit((100, 50), 400., 320., 2.), (50., 25.));
    }

    #[test]
    fn shrinking_averages_every_pixel_and_swaps_to_bgra() {
        let path = std::env::temp_dir().join(format!("aig-shrink-{}.png", std::process::id()));
        // One-pixel stripes of red and black: picking single pixels gives either, never the mean.
        let stripes =
            image::RgbaImage::from_fn(64, 64, |x, _| image::Rgba([if x % 2 == 0 { 255 } else { 0 }, 0, 0, 255]));
        stripes.save(&path).unwrap();
        assert_eq!(dims(&path), Some((64, 64)));
        let small = shrink(&path, (16, 16)).unwrap();
        let bytes = small.as_bytes(0).unwrap();
        assert_eq!(bytes.len(), 16 * 16 * 4);
        let middle = &bytes[(8 * 16 + 8) * 4..][..4];
        assert!((100..=155).contains(&middle[2]) && middle[0] == 0 && middle[3] == 255, "{middle:?}");
        std::fs::write(&path, "not a picture").unwrap();
        assert!(shrink(&path, (16, 16)).is_none());
        std::fs::remove_file(&path).ok();
    }
}
