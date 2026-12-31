//! Things GTK has no widget for: line icons, app tiles, progress rings, pictures.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::rc::Rc;

use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib, pango};

use crate::model::Card;
use crate::theme;

// ---- icons ---------------------------------------------------------------------------

/// Stroke paths on a 24 × 24 grid, from the design.
fn path(name: &str) -> &'static str {
    match name {
        "search" => "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM16.5 16.5 21 21",
        "aur" => {
            "M9 5a3 3 0 1 0 0 6 3 3 0 0 0 0-6zM3 19c0-3.3 2.4-5.5 6-5.5s6 2.2 6 5.5M16 5.4a3 3 0 0 1 0 5.2M17.5 14c2.2.8 3.5 2.5 3.5 5"
        }
        "official" => "M12 3l8 4.5v9L12 21l-8-4.5v-9zM4 7.5l8 4.5 8-4.5M12 12v9",
        "check" => "M5 12.5 10 17.5 19.5 7",
        "up" => "M12 19V6M6 11.5 12 5.5l6 6",
        "down" => "M6 9l6 6 6-6",
        "back" => "M15 5l-7 7 7 7",
        "next" => "M9 5l7 7-7 7",
        "offline" => {
            "M7 18a4 4 0 0 1-.6-8A6 6 0 0 1 10 6M14 6.3A6 6 0 0 1 17.8 11 3.6 3.6 0 0 1 19.5 17M4 3l16 18"
        }
        "installed" => "M5 5h14l2 8v6H3v-6zM3 13h18M7 16h2",
        "settings" => {
            "M4 7h9M17 7h3M4 17h3M11 17h9M15 5a2 2 0 1 0 0 4 2 2 0 0 0 0-4zM9 15a2 2 0 1 0 0 4 2 2 0 0 0 0-4z"
        }
        "categories" => "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
        "updates" => "M12 4v11M7.5 10.5 12 15l4.5-4.5M5 20h14",
        "discover" => "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM15.5 8.5l-2 5-5 2 2-5z",
        "activity" => "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM12 7v5l3.5 2",
        "cross" => "M6 6l12 12M18 6 6 18",
        "warning" => "M12 4 2.8 20h18.4zM12 10v4.5M12 17.2v.3",
        "swap" => "M4 8h14M14.5 4.5 18 8l-3.5 3.5M20 16H6M9.5 12.5 6 16l3.5 3.5",
        "menu" => "M4 7h16M4 12h16M4 17h16",
        "picture" => "M4 5h16v14H4zM4 16l5-5 4 4 2.5-2.5L20 17M15.5 8.7v.1",
        "restart" => "M19.5 12a7.5 7.5 0 1 1-2.3-5.4M19.5 3.5v4h-4",
        "game" => {
            "M7 7h10a4.5 4.5 0 0 1 4.4 5.4l-.8 4a2.3 2.3 0 0 1-4 1L14.8 15.500H9.200L7.400 17.400a2.300 2.300 0 0 1-4-1l-.8-4A4.500 4.500 0 0 1 7 7zM8 10v3M6.500 11.500h3M15.500 10.500v.1M17.500 12.500v.1"
        }
        "question" => {
            "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18zM9.500 9.500a2.500 2.500 0 1 1 3.500 2.300c-.7.4-1 .9-1 1.700M12 16.800v.1"
        }
        "dmon" => "M12 2.5 21 7.5v9L12 21.5 3 16.5v-9z",
        _ => "",
    }
}

type Mask = (String, i32, String);

thread_local! {
    static MASKS: RefCell<HashMap<Mask, Option<Pixbuf>>> = RefCell::default();
    static IMAGES: RefCell<HashMap<(String, i32, i32), Pixbuf>> = RefCell::default();
}

fn mask(name: &str, pixels: i32, stroke: &str) -> Option<Pixbuf> {
    MASKS.with(|masks| {
        let key = (name.to_string(), pixels, stroke.to_string());
        masks
            .borrow_mut()
            .entry(key)
            .or_insert_with(|| {
                let svg = format!(
                    "<svg xmlns='http://www.w3.org/2000/svg' width='{pixels}' height='{pixels}' viewBox='0 0 24 24' fill='none' stroke='#000' stroke-width='{stroke}' stroke-linecap='round' stroke-linejoin='round'><path d='{}'/></svg>",
                    path(name)
                );
                let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(svg.into_bytes()));
                Pixbuf::from_stream(&stream, gio::Cancellable::NONE).ok()
            })
            .clone()
    })
}

fn paint_icon(
    cr: &cairo::Context,
    name: &str,
    size: i32,
    stroke: &str,
    scale: i32,
    colour: &gdk::RGBA,
) {
    let Some(pixbuf) = mask(name, size * scale, stroke) else {
        return;
    };
    let Some(surface) = pixbuf.create_surface(scale, None::<&gdk::Window>) else {
        return;
    };
    cr.set_source_rgba(colour.red(), colour.green(), colour.blue(), colour.alpha());
    let _ = cr.mask_surface(&surface, 0.0, 0.0);
}

/// A line icon in the text colour around it.
pub fn icon(name: &'static str, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_size_request(size, size);
    area.set_halign(gtk::Align::Center);
    area.set_valign(gtk::Align::Center);
    area.style_context().add_class("ic");
    let stroke = if size <= 16 { "2.2" } else { "1.75" };
    area.connect_draw(move |area, cr| {
        let context = area.style_context();
        paint_icon(
            cr,
            name,
            size,
            stroke,
            area.scale_factor(),
            &context.color(context.state()),
        );
        glib::Propagation::Stop
    });
    area
}

/// Archon's mark, in its own colours on every theme.
pub fn logo(size: i32) -> gtk::DrawingArea {
    const MARK: &str = include_str!("../data/mark.svg");
    let area = gtk::DrawingArea::new();
    area.set_size_request(size, size);
    area.set_valign(gtk::Align::Center);
    let image: RefCell<Option<(i32, Pixbuf)>> = RefCell::default();
    area.connect_draw(move |area, cr| {
        let scale = area.scale_factor();
        let mut image = image.borrow_mut();
        if image.as_ref().is_none_or(|(at, _)| *at != scale) {
            let stream =
                gio::MemoryInputStream::from_bytes(&glib::Bytes::from_static(MARK.as_bytes()));
            let pixels = size * scale;
            *image =
                Pixbuf::from_stream_at_scale(&stream, pixels, pixels, true, gio::Cancellable::NONE)
                    .ok()
                    .map(|image| (scale, image));
        }
        if let Some((_, image)) = image.as_ref() {
            let one = 1.0 / f64::from(scale);
            cr.scale(one, one);
            let free = |all: i32, used: i32| f64::from((all * scale - used) / 2);
            cr.set_source_pixbuf(image, free(size, image.width()), free(size, image.height()));
            let _ = cr.paint();
        }
        glib::Propagation::Stop
    });
    area
}

pub fn colour(widget: &impl IsA<gtk::Widget>, name: &str) -> gdk::RGBA {
    widget
        .style_context()
        .lookup_color(name)
        .unwrap_or(gdk::RGBA::BLACK)
}

fn set(cr: &cairo::Context, c: gdk::RGBA) {
    cr.set_source_rgba(c.red(), c.green(), c.blue(), c.alpha());
}

/// Corners: top left, top right, bottom right, bottom left.
fn rounded(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: [f64; 4]) {
    cr.new_sub_path();
    cr.arc(x + w - r[1], y + r[1], r[1], -FRAC_PI_2, 0.0);
    cr.arc(x + w - r[2], y + h - r[2], r[2], 0.0, FRAC_PI_2);
    cr.arc(x + r[3], y + h - r[3], r[3], FRAC_PI_2, PI);
    cr.arc(x + r[0], y + r[0], r[0], PI, PI + FRAC_PI_2);
    cr.close_path();
}

// ---- pictures ------------------------------------------------------------------------

/// Decodes a file away from the window's thread. The picture covers w × h, or
/// fits inside it when `cover` is false.
fn decode(file: String, w: i32, h: i32, cover: bool, done: impl FnOnce(Option<Pixbuf>) + 'static) {
    let key = (file.clone(), w, h);
    if let Some(known) = IMAGES.with(|i| i.borrow().get(&key).cloned()) {
        return done(Some(known));
    }
    let work = gio::spawn_blocking(move || {
        let (iw, ih) = Pixbuf::file_info(&file)
            .map(|(_, iw, ih)| (iw, ih))
            .unwrap_or((0, 0));
        let pixbuf = if cover && iw > 0 && ih > 0 {
            let factor = (f64::from(w) / f64::from(iw))
                .max(f64::from(h) / f64::from(ih))
                .min(1.0);
            let size = |n: i32| ((f64::from(n) * factor).round() as i32).max(1);
            Pixbuf::from_file_at_scale(&file, size(iw), size(ih), true).ok()?
        } else {
            Pixbuf::from_file_at_scale(&file, w, h, true).ok()?
        };
        let shape = (
            pixbuf.has_alpha(),
            pixbuf.width(),
            pixbuf.height(),
            pixbuf.rowstride(),
        );
        Some((pixbuf.read_pixel_bytes(), shape))
    });
    glib::spawn_future_local(async move {
        let decoded = work
            .await
            .ok()
            .flatten()
            .map(|(bytes, (alpha, w, h, stride))| {
                Pixbuf::from_bytes(&bytes, Colorspace::Rgb, alpha, 8, w, h, stride)
            });
        if let Some(pixbuf) = &decoded {
            IMAGES.with(|images| {
                let mut images = images.borrow_mut();
                // icons are small; this bounds a long evening of browsing
                if images.len() > 900 {
                    images.clear();
                }
                images.insert(key, pixbuf.clone());
            });
        }
        done(decoded);
    });
}

/// A picture that covers its area with rounded corners. `load` gives it a file.
#[derive(Clone)]
pub struct Picture {
    pub area: gtk::DrawingArea,
    image: Rc<RefCell<Option<Pixbuf>>>,
}

impl Picture {
    pub fn new(radius: [f64; 4]) -> Self {
        let area = gtk::DrawingArea::new();
        let image: Rc<RefCell<Option<Pixbuf>>> = Rc::default();
        let shown = image.clone();
        area.connect_draw(move |area, cr| {
            let (w, h) = (
                f64::from(area.allocated_width()),
                f64::from(area.allocated_height()),
            );
            rounded(cr, 0.0, 0.0, w, h, radius);
            set(cr, colour(area, "elevated"));
            let _ = cr.fill_preserve();
            cr.clip();
            if let Some(image) = shown.borrow().as_ref() {
                let (iw, ih) = (f64::from(image.width()), f64::from(image.height()));
                let factor = (w / iw).max(h / ih);
                cr.scale(factor, factor);
                cr.set_source_pixbuf(image, (w / factor - iw) / 2.0, (h / factor - ih) / 2.0);
                let _ = cr.paint();
            } else {
                cr.translate((w - 24.0) / 2.0, (h - 24.0) / 2.0);
                paint_icon(
                    cr,
                    "picture",
                    24,
                    "1.75",
                    area.scale_factor(),
                    &colour(area, "faint"),
                );
            }
            glib::Propagation::Stop
        });
        Self { area, image }
    }

    /// `then` learns the picture's own proportions.
    pub fn load(
        &self,
        file: &str,
        w: i32,
        h: i32,
        then: impl FnOnce(&gtk::DrawingArea, f64) + 'static,
    ) {
        let (weak, image) = (self.area.downgrade(), self.image.clone());
        let scale = self.area.scale_factor();
        decode(
            file.to_string(),
            w * scale,
            h * scale,
            true,
            move |pixbuf| {
                let (Some(area), Some(pixbuf)) = (weak.upgrade(), pixbuf) else {
                    return;
                };
                let ratio = f64::from(pixbuf.width()) / f64::from(pixbuf.height().max(1));
                image.replace(Some(pixbuf));
                then(&area, ratio);
                area.queue_draw();
            },
        );
    }
}

// ---- app tiles -----------------------------------------------------------------------

/// Where the app's own icon is: the catalogue's file, else the desktop's icon theme.
fn icon_file(card: &Card, size: i32) -> Option<String> {
    if let Some(file) = &card.icon {
        return Some(file.clone());
    }
    let theme = gtk::IconTheme::default()?;
    card.icon_names.iter().find_map(|name| {
        if name.starts_with('/') {
            return Some(name.clone()).filter(|p| std::path::Path::new(p).is_file());
        }
        let found = theme.lookup_icon(name, size, gtk::IconLookupFlags::FORCE_REGULAR)?;
        let file = found.filename()?.to_str()?.to_string();
        // one-colour line icons are no app icons
        (!file.contains("symbolic")).then_some(file)
    })
}

pub fn has_icon(card: &Card) -> bool {
    icon_file(card, 128).is_some()
}

/// The app's icon on a tile; its first letter when it has none.
pub fn tile(card: &Card, size: i32) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_size_request(size, size);
    area.set_valign(gtk::Align::Center);
    area.set_halign(gtk::Align::Center);
    let image: Rc<RefCell<Option<(i32, Pixbuf)>>> = Rc::default();
    let inner = (f64::from(size) * 0.72).round() as i32;
    // Always request a high-res source (SVG or >=128px PNG) so GTK never picks a tiny 32px mip.
    let file = icon_file(card, (inner * 4).max(128));
    let lettered = Rc::new(Cell::new(file.is_none()));
    let requested_scale = Rc::new(Cell::new(0i32));
    let letter = card
        .name
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    let corner = card.name.chars().map(|c| c as u32).sum::<u32>() % 4;
    area.connect_draw(move |area, cr| {
        let scale = area.scale_factor().max(1);
        if let Some(ref path) = file
            && requested_scale.get() != scale
        {
            requested_scale.set(scale);
            let (weak, image, lettered) = (area.downgrade(), image.clone(), lettered.clone());
            let pixels = inner * scale;
            decode(path.clone(), pixels, pixels, false, move |pixbuf| {
                lettered.set(pixbuf.is_none());
                image.replace(pixbuf.map(|p| (scale, p)));
                if let Some(area) = weak.upgrade() {
                    area.queue_draw();
                }
            });
        }
        let s = f64::from(size);
        rounded(cr, 0.5, 0.5, s - 1.0, s - 1.0, [s * 0.25; 4]);
        set(cr, colour(area, "elevated"));
        let _ = cr.fill_preserve();
        set(cr, colour(area, "border"));
        cr.set_line_width(1.0);
        let _ = cr.stroke_preserve();
        cr.clip();
        if let Some((img_scale, pix)) = image.borrow().as_ref() {
            let fscale = f64::from(*img_scale);
            let dx = ((s * fscale - f64::from(pix.width())) / 2.0).round();
            let dy = ((s * fscale - f64::from(pix.height())) / 2.0).round();
            cr.scale(1.0 / fscale, 1.0 / fscale);
            cr.set_source_pixbuf(pix, dx, dy);
            let _ = cr.paint();
        } else if lettered.get() {
            let (left, top) = (corner >= 2, corner == 0 || corner == 3);
            let at = |start: bool| if start { s * 0.08 } else { s * 0.92 };
            cr.arc(at(left), at(top), s * 0.32, 0.0, TAU);
            set(cr, colour(area, "surface"));
            let _ = cr.fill_preserve();
            set(cr, colour(area, "faint"));
            let _ = cr.stroke();
            let layout = area.create_pango_layout(Some(&letter));
            let mut font = pango::FontDescription::from_string("JetBrains Mono Bold");
            font.set_absolute_size(s * 0.47 * f64::from(pango::SCALE));
            layout.set_font_description(Some(&font));
            let (w, h) = layout.pixel_size();
            cr.move_to((s - f64::from(w)) / 2.0, (s - f64::from(h)) / 2.0);
            set(cr, colour(area, "fg"));
            pangocairo_show(area, cr, &layout, w, h, s);
        }
        glib::Propagation::Stop
    });
    area
}

fn pangocairo_show(
    area: &gtk::DrawingArea,
    cr: &cairo::Context,
    layout: &pango::Layout,
    w: i32,
    h: i32,
    s: f64,
) {
    let context = area.style_context();
    gtk::render_layout(
        &context,
        cr,
        (s - f64::from(w)) / 2.0,
        (s - f64::from(h)) / 2.0,
        layout,
    );
}

// ---- progress ------------------------------------------------------------------------

/// A ring that shows a fraction, or turns while there is none to show.
#[derive(Clone)]
pub struct Ring {
    pub area: gtk::DrawingArea,
    fraction: Rc<Cell<Option<f64>>>,
}

impl Ring {
    pub fn new(size: i32) -> Self {
        let area = gtk::DrawingArea::new();
        area.set_size_request(size, size);
        area.set_valign(gtk::Align::Center);
        area.set_halign(gtk::Align::Center);
        let fraction = Rc::new(Cell::new(None));
        let shown = fraction.clone();
        area.connect_draw(move |area, cr| {
            let s = f64::from(size);
            let width = s * 0.125;
            cr.set_line_width(width);
            cr.set_line_cap(cairo::LineCap::Round);
            let r = (s - width) / 2.0;
            cr.arc(s / 2.0, s / 2.0, r, 0.0, TAU);
            set(cr, colour(area, "border"));
            let _ = cr.stroke();
            let (from, part): (f64, f64) = match shown.get() {
                Some(part) => (0.0, part),
                None if theme::moves() => {
                    let time = area.frame_clock().map_or(0, |c| c.frame_time());
                    ((time % 1_100_000) as f64 / 1_100_000.0 * TAU, 0.28)
                }
                None => (0.0, 0.28),
            };
            if part > 0.0 {
                cr.new_path();
                cr.arc(
                    s / 2.0,
                    s / 2.0,
                    r,
                    from - FRAC_PI_2,
                    from - FRAC_PI_2 + part.min(1.0) * TAU,
                );
                set(cr, colour(area, "accent"));
                let _ = cr.stroke();
            }
            glib::Propagation::Stop
        });
        let turning = fraction.clone();
        area.add_tick_callback(move |area, _| {
            if turning.get().is_none() && area.is_mapped() && theme::moves() {
                area.queue_draw();
            }
            glib::ControlFlow::Continue
        });
        Self { area, fraction }
    }

    pub fn set(&self, fraction: Option<f64>) {
        if self.fraction.replace(fraction) != fraction {
            self.area.queue_draw();
        }
    }
}
