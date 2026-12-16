//! Carrying a theme from the core into egui, and drawing a tile.
//!
//! Neither colours nor dimensions live here. Colours arrive from
//! [`photosite_core::theme`] as data, dimensions from the settings. This file
//! does one thing: take them and draw by them.

use egui::{Color32, CornerRadius, FontId, Rect, Stroke, StrokeKind, Vec2};
use photosite_core::domain::{Flag, Organisation};
use photosite_core::place::Verdict;
use photosite_core::settings::Gallery;
use photosite_core::theme::{Color, Palette};

pub fn color(value: Color) -> Color32 {
    Color32::from_rgb(value.r, value.g, value.b)
}

/// What to write on the accent colour with: the window's own colour or the
/// text's, whichever stands out more against it. A light theme has a dark
/// accent and a dark theme a light one, and the words on a button have to
/// be read on both.
pub fn on_accent(palette: &Palette) -> Color32 {
    let (window, text) = (
        photosite_core::theme::contrast(palette.accent, palette.window),
        photosite_core::theme::contrast(palette.accent, palette.text),
    );
    color(if window >= text {
        palette.window
    } else {
        palette.text
    })
}

/// Runs the palette through egui.
///
/// **Every** colour slot egui has is set. Whatever is left alone the toolkit
/// fills in its own way, and its defaults argue with a foreign palette — that
/// is how dark grey text on a grey background appears, to be hunted down one
/// instance at a time afterwards.
///
/// `override_text_color` is deliberately unused: it would force one colour on
/// all text and erase the difference between ordinary, secondary and
/// disabled.
pub fn apply(ctx: &egui::Context, palette: &Palette, dark: bool, scale: f32) {
    let mut visuals = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    // Surfaces
    visuals.panel_fill = color(palette.panel);
    visuals.window_fill = color(palette.window);
    visuals.extreme_bg_color = color(palette.well);
    visuals.faint_bg_color = color(palette.tile);
    visuals.code_bg_color = color(palette.well);
    visuals.text_edit_bg_color = Some(color(palette.well));

    // Text
    visuals.override_text_color = None;
    visuals.weak_text_color = Some(color(palette.dim));
    visuals.weak_text_alpha = 1.0;
    visuals.warn_fg_color = color(palette.warn);
    visuals.error_fg_color = color(palette.error);
    visuals.hyperlink_color = color(palette.accent);

    // Frames and selection
    visuals.window_stroke = egui::Stroke::new(1.0, color(palette.bevel_light));
    visuals.window_corner_radius = CornerRadius::same(4);
    visuals.menu_corner_radius = CornerRadius::same(4);
    visuals.selection.bg_fill = color(palette.accent).gamma_multiply(0.45);
    visuals.selection.stroke = egui::Stroke::new(1.0, color(palette.text));

    for (widget, fill, hrana) in [
        (
            &mut visuals.widgets.noninteractive,
            palette.panel,
            palette.bevel_dark,
        ),
        (
            &mut visuals.widgets.inactive,
            palette.tile,
            palette.bevel_dark,
        ),
        (
            &mut visuals.widgets.hovered,
            palette.caption,
            palette.bevel_light,
        ),
        (&mut visuals.widgets.active, palette.caption, palette.accent),
        (&mut visuals.widgets.open, palette.tile, palette.bevel_light),
    ] {
        widget.bg_fill = color(fill);
        widget.weak_bg_fill = color(fill);
        widget.bg_stroke = egui::Stroke::new(1.0, color(hrana));
        widget.fg_stroke = egui::Stroke::new(1.0, color(palette.text));
        widget.corner_radius = CornerRadius::same(3);
        // As far out as the edge is wide, in every state. The toolkit takes
        // the edge's width off a button's padding and gives the expansion
        // back, and its own themes have neither at rest. Ours has an edge
        // at rest and had no expansion, so a button that draws no frame
        // until the pointer is on it — every chip in the filter — was an
        // edge smaller all round at rest, and grew under the pointer.
        widget.expansion = widget.bg_stroke.width;
    }

    // Into both slots, not only the active one.
    //
    // `set_visuals` writes under whichever theme is currently chosen. At
    // startup the system has not yet said whether it is in dark or light
    // mode, so egui uses dark; the moment the answer arrives and says
    // "light", it switches to the light slot — which still holds its own
    // colours. The settings window then glows white in the middle of a dark
    // application.
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);
    ctx.set_theme(if dark {
        egui::ThemePreference::Dark
    } else {
        egui::ThemePreference::Light
    });
    // A factor over what the system asks for, not a replacement of it.
    // `set_pixels_per_point` was here and it silently threw away the
    // display's own scale: on a 3840x2400 notebook at 225% everything came
    // out at a hundred percent, which is to say unreadable.
    ctx.set_zoom_factor(scale.clamp(0.5, 3.0));
}

/// Height of the caption strip; zero when captions are not shown.
pub fn caption_height(gallery: &Gallery) -> f32 {
    if gallery.show_captions {
        gallery.caption_height as f32
    } else {
        0.0
    }
}

/// Tile height from the settings: image, caption strip and frame.
pub fn tile_height(gallery: &Gallery) -> f32 {
    (gallery.tile_size * gallery.tile_aspect) as f32
        + caption_height(gallery)
        + gallery.tile_padding as f32
}

/// A little triangle, pointing down or up.
///
/// Drawn and not written, for the same reason as the star and as the folder
/// tree's own: the default font has neither `▲` nor `▼` and an absent glyph
/// comes out as an empty box.
pub fn caret(painter: &egui::Painter, centre: egui::Pos2, down: bool, fill: Color32) {
    let reach = 4.0;
    let points = if down {
        vec![
            egui::pos2(centre.x - reach, centre.y - reach * 0.5),
            egui::pos2(centre.x + reach, centre.y - reach * 0.5),
            egui::pos2(centre.x, centre.y + reach * 0.75),
        ]
    } else {
        vec![
            egui::pos2(centre.x - reach, centre.y + reach * 0.5),
            egui::pos2(centre.x + reach, centre.y + reach * 0.5),
            egui::pos2(centre.x, centre.y - reach * 0.75),
        ]
    };
    painter.add(egui::Shape::convex_polygon(points, fill, Stroke::NONE));
}

/// A five-pointed star, drawn rather than written.
///
/// The default font has no `★` — the same reason the folder tree draws its
/// own triangles. A glyph that is not there comes out as an empty box, and a
/// rating is the last thing that should be guesswork.
///
/// Ten points around the centre, filled as a fan. A star is concave, so a
/// convex polygon would fill it wrong.
///
/// A fan on its own has stairs for edges: the toolkit softens the outlines
/// it draws and leaves a mesh exactly as it is handed over. So the fan stops
/// half a pixel short and a hairline of the same colour goes round it, and
/// that hairline is what the eye reads as the edge — sharp, and smooth.
pub fn star(painter: &egui::Painter, centre: egui::Pos2, radius: f32, fill: Color32) {
    let centre = egui::pos2(centre.x.round(), centre.y.round());
    let points = star_points(centre, (radius - 0.5).max(1.0));
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(centre, fill);
    for point in &points {
        mesh.colored_vertex(*point, fill);
    }

    for point in 0..10u32 {
        mesh.add_triangle(0, 1 + point, 1 + (point + 1) % 10);
    }

    painter.add(egui::Shape::mesh(mesh));
    painter.add(egui::Shape::closed_line(points, Stroke::new(1.0, fill)));
}

/// The same star as an outline: a star that could be given and has not
/// been. Hollow rather than grey, so that three stars out of five read as
/// three and not as five in two colours.
pub fn star_outline(painter: &egui::Painter, centre: egui::Pos2, radius: f32, colour: Color32) {
    let centre = egui::pos2(centre.x.round(), centre.y.round());
    let points = star_points(centre, (radius - 0.5).max(1.0));
    painter.add(egui::Shape::closed_line(points, Stroke::new(1.0, colour)));
}

/// The ten corners of a star, from the top one round. Both callers put the
/// centre on a whole point first: a star drawn a third of a pixel off is the
/// same star smeared.
fn star_points(centre: egui::Pos2, radius: f32) -> Vec<egui::Pos2> {
    use std::f32::consts::{FRAC_PI_2, PI};

    (0..10)
        .map(|point| {
            let angle = -FRAC_PI_2 + point as f32 * PI / 5.0;
            let reach = if point % 2 == 0 {
                radius
            } else {
                radius * 0.42
            };
            centre + Vec2::angled(angle) * reach
        })
        .collect()
}

/// A scrollbar that is always there, the way a file manager's is.
///
/// The toolkit's own fades out when the wheel stops and floats over the
/// content when it comes back, which is right for a web page and wrong
/// beside a splitter: a bar that appears where a hand is already reaching
/// for the splitter is a bar that gets grabbed instead. This one has its
/// own strip of room, its own track, and never goes away.
///
/// It is as wide as a file manager's too, and its handle never shrinks
/// below something a hand can take hold of: in a folder of five thousand
/// photographs the toolkit's own would be twelve points of an eight-point
/// strip. [`scroll_grip`] draws the grip on it.
pub fn solid_scrollbar(ui: &mut egui::Ui) {
    ui.spacing_mut().scroll = egui::style::ScrollStyle {
        bar_width: SCROLLBAR,
        handle_min_length: 32.0,
        bar_inner_margin: 2.0,
        bar_outer_margin: 0.0,
        dormant_background_opacity: 1.0,
        active_background_opacity: 1.0,
        interact_background_opacity: 1.0,
        dormant_handle_opacity: 1.0,
        active_handle_opacity: 1.0,
        interact_handle_opacity: 1.0,
        ..egui::style::ScrollStyle::solid()
    };
}

/// How wide the scrollbar of [`solid_scrollbar`] is.
const SCROLLBAR: f32 = 14.0;

/// Where the handle of a scrollbar stands on its track: how far from the
/// track's start, and how long it is. Nothing when everything fits and
/// there is nowhere to scroll.
///
/// The toolkit's own sums, done again: it draws the handle and does not say
/// where, and the grip has to land on it.
fn handle_on_track(track: f32, content: f32, offset: f32, least: f32) -> Option<(f32, f32)> {
    let reach = content - track;
    if reach <= 0.0 || track <= 0.0 {
        return None;
    }

    let length = (track * track / content).max(least).min(track);
    let from = (offset / reach).clamp(0.0, 1.0) * (track - length);
    Some((from, length))
}

/// The grip on the handle of a vertical scrollbar: an edge around it and
/// three short lines across its middle, the way a file manager marks the
/// part that is taken hold of. Called after a scroll area dressed by
/// [`solid_scrollbar`] has been shown, with what it handed back.
///
/// The toolkit draws the handle as a plain block barely lighter than its
/// track. The block stays the toolkit's, lit under the mouse as before;
/// this only draws on top of it.
pub fn scroll_grip<R>(
    ui: &egui::Ui,
    area: &egui::scroll_area::ScrollAreaOutput<R>,
    palette: &Palette,
) {
    let style = &ui.spacing().scroll;
    let track = area.inner_rect;
    let Some((from, length)) = handle_on_track(
        track.height(),
        area.content_size.y,
        area.state.offset.y,
        style.handle_min_length,
    ) else {
        return;
    };

    let handle = egui::Rect::from_min_size(
        egui::pos2(track.max.x + style.bar_inner_margin, track.min.y + from),
        Vec2::new(style.bar_width, length),
    );
    let painter = ui.painter();
    painter.rect_stroke(
        handle,
        3,
        egui::Stroke::new(1.0, color(palette.bevel_light)),
        egui::StrokeKind::Inside,
    );

    let middle = handle.center();
    let across = egui::Rangef::new(middle.x - 3.0, middle.x + 3.0);
    for line in [-3.0, 0.0, 3.0] {
        painter.hline(
            across,
            painter.round_to_pixel_center(middle.y + line),
            egui::Stroke::new(1.0, color(palette.dim)),
        );
    }
}

/// Text in bold, from a font that comes in one weight: the same galley again
/// a pixel to the right, once for every pixel a point is wide. Offset by
/// whole pixels because text is snapped to them, and half of one would land
/// on the first copy and thicken nothing.
pub fn bold(
    painter: &egui::Painter,
    at: egui::Pos2,
    galley: std::sync::Arc<egui::Galley>,
    colour: Color32,
) {
    let pixel = 1.0 / painter.pixels_per_point();
    let copies = painter.pixels_per_point().round().max(1.0) as usize;
    for copy in 1..=copies {
        painter.galley(
            egui::pos2(at.x + pixel * copy as f32, at.y),
            galley.clone(),
            colour,
        );
    }
    painter.galley(at, galley, colour);
}

/// A folder, as Explorer draws one: a yellow body with a tab on the top
/// left, and a lighter front when it is open.
pub fn folder(painter: &egui::Painter, rect: Rect, open: bool) {
    let back = Color32::from_rgb(0xDC, 0xA8, 0x2E);
    let front = if open {
        Color32::from_rgb(0xF7, 0xD4, 0x6A)
    } else {
        Color32::from_rgb(0xF2, 0xC5, 0x4E)
    };
    let tab = Rect::from_min_size(
        rect.min,
        Vec2::new(rect.width() * 0.45, rect.height() * 0.3),
    );
    painter.rect_filled(
        tab,
        CornerRadius {
            nw: 2,
            ne: 2,
            sw: 0,
            se: 0,
        },
        back,
    );
    let body = Rect::from_min_max(
        egui::pos2(rect.min.x, rect.min.y + rect.height() * 0.2),
        rect.max,
    );
    painter.rect_filled(body, CornerRadius::same(1), back);
    let face = Rect::from_min_max(
        egui::pos2(rect.min.x + 1.0, rect.min.y + rect.height() * 0.4),
        egui::pos2(rect.max.x - 1.0, rect.max.y - 1.0),
    );
    painter.rect_filled(face, CornerRadius::same(1), front);
}

/// The colour a number of stars is drawn in: gold for five, and darker and
/// greyer for each star fewer, down to a grey with a tint of yellow left in
/// it for one. So the tile says how many at a glance, before the number in
/// the star can be read.
pub fn rating_color(stars: u8) -> Color32 {
    match stars {
        5 => Color32::from_rgb(0xF2, 0xC5, 0x4E),
        4 => Color32::from_rgb(0xD4, 0xA8, 0x3C),
        3 => Color32::from_rgb(0xB0, 0x8A, 0x2E),
        2 => Color32::from_rgb(0x8C, 0x7A, 0x45),
        _ => Color32::from_rgb(0x7A, 0x75, 0x62),
    }
}

/// One star with the number of stars written in it.
///
/// `radius` is the star's own; the digit is sized to sit inside the star's
/// body rather than its points, and is dark on every colour the star can be,
/// because all of them are light enough for that.
pub fn rating_badge(painter: &egui::Painter, centre: egui::Pos2, radius: f32, stars: u8) {
    star(painter, centre, radius, rating_color(stars));
    painter.text(
        centre + Vec2::new(0.0, radius * 0.08),
        egui::Align2::CENTER_CENTER,
        stars.to_string(),
        FontId::proportional(radius * 1.05),
        Color32::from_black_alpha(210),
    );
}

/// The colour of a verdict about a position.
///
/// Its own colours and not the palette's, for the same reason the label
/// swatch has its own: a traffic light that is not green, amber and red is
/// not a traffic light. `None` for a verdict worth no mark at all.
pub fn verdict_color(verdict: Verdict) -> Option<Color32> {
    match verdict {
        Verdict::Nowhere => None,
        Verdict::Precise => Some(Color32::from_rgb(0x4C, 0xAF, 0x50)),
        Verdict::Approximate => Some(Color32::from_rgb(0xF2, 0xA3, 0x3A)),
        Verdict::Doubtful => Some(Color32::from_rgb(0xE0, 0x5A, 0x4C)),
    }
}

/// A map pin, drawn rather than written.
///
/// v1 used an emoji and got away with it on one platform. A shape needs no
/// font to be installed and no fallback to be right.
pub fn pin(painter: &egui::Painter, centre: egui::Pos2, radius: f32, fill: Color32) {
    let head = egui::pos2(centre.x, centre.y - radius * 0.25);
    painter.circle_filled(head, radius * 0.75, fill);
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(head.x - radius * 0.55, head.y + radius * 0.45),
            egui::pos2(head.x + radius * 0.55, head.y + radius * 0.45),
            egui::pos2(head.x, centre.y + radius),
        ],
        fill,
        Stroke::NONE,
    ));
}

/// What somebody said about a photograph, over the photograph.
///
/// Everything sits on a dark plate rather than straight on the picture. A
/// rating drawn in the palette's own colours disappears against a bright sky
/// or a dark forest depending on the theme, and which of the two is pure
/// chance.
///
/// A tile nobody has said anything about gets nothing drawn at all, which is
/// most tiles in most libraries.
///
/// What was drawn comes back with where it was drawn, so that the pointer
/// resting on a mark can be told what the mark means. A mark nobody can
/// read is a smudge on a photograph.
pub fn badges(
    painter: &egui::Painter,
    well: Rect,
    palette: &Palette,
    organisation: &Organisation,
    verdict: Verdict,
    people: &[photosite_core::people::Tag],
) -> Vec<(Rect, Mark)> {
    let mut marks = Vec::new();

    // A rejected photograph is still there — it only fades. Deleting is a
    // separate, deliberate step, and dimming is what says so.
    if organisation.flag == Flag::Rejected {
        painter.rect_filled(well, CornerRadius::ZERO, Color32::from_black_alpha(150));
    }

    let size = (well.height() * 0.09).clamp(5.0, 11.0);
    let pad = size * 0.6;

    // Everything said along the bottom stands in one row on the bottom
    // edge: the star, the people and the lines of text from the left, the
    // pin in the right corner. A second row above the first put the dots a
    // third of the way up the photograph, which is in front of the picture
    // rather than beside it.
    let gap = pad * 0.5;
    let mut left = well.min.x + pad;
    let mut right = well.max.x - pad;

    // A doubted position, and only a doubted one. A pin on every photograph
    // that carries coordinates would be on most of a phone's library and
    // would say nothing; this one means "worth a look".
    if verdict.is_doubted()
        && let Some(fill) = verdict_color(verdict)
    {
        let side = size * 2.0;
        let spot = Rect::from_min_size(
            egui::pos2(right - side, well.max.y - pad - side),
            Vec2::splat(side),
        );
        painter.rect_filled(spot, CornerRadius::same(2), Color32::from_black_alpha(120));
        pin(painter, spot.center(), size * 0.8, fill);
        marks.push((spot, Mark::Position(verdict)));
        right = spot.min.x - gap;
    }

    // One star with the number in it, rather than a row of five. Five stars
    // across a tile are a fifth of its width and say "rated" long before
    // they say how much; one star in a colour that darkens as the stars go
    // says both at a glance and takes the room of a label swatch.
    if organisation.rating > 0 {
        let side = size * 2.2;
        let plate =
            Rect::from_min_size(egui::pos2(left, well.max.y - pad - side), Vec2::splat(side));
        painter.rect_filled(plate, CornerRadius::same(2), Color32::from_black_alpha(120));
        rating_badge(painter, plate.center(), size * 0.95, organisation.rating);
        marks.push((plate, Mark::Rating(organisation.rating)));
        left = plate.max.x + gap;
    }

    // Described: a title and a description, which is what a describe run
    // leaves behind and what it looks for before it skips a photograph. A
    // few lines of text, in white rather than a colour: it says that
    // something is there, not that something is wrong. It keeps its place
    // in the row before the people are counted, being of one width.
    let described = organisation.is_described();
    let described_side = size * 2.0;
    if described {
        right -= described_side + gap;
    }

    // Who is on it, as a row of dots in their own colours. No names: at
    // three pixels high a name is a smudge, and the colour is what says
    // "the same person as on that other tile". As many as the row has room
    // for, and never more than six.
    if !people.is_empty() {
        let dot = size * 1.4;
        let step = dot + pad * 0.4;
        let room = ((right - left - pad * 0.6) / step).floor().max(1.0) as usize;
        let shown = people.len().min(6).min(room);
        let height = dot + pad * 0.6;
        let plate = Rect::from_min_size(
            egui::pos2(left, well.max.y - pad - height),
            Vec2::new(step * shown as f32 + pad * 0.6, height),
        );
        painter.rect_filled(plate, CornerRadius::same(2), Color32::from_black_alpha(120));
        for (index, tag) in people.iter().take(shown).enumerate() {
            let colour = photosite_core::theme::person_color(tag.id);
            let centre = egui::pos2(
                plate.min.x + pad * 0.3 + dot / 2.0 + index as f32 * step,
                plate.center().y,
            );
            bead(
                painter,
                centre,
                dot / 2.0,
                Color32::from_rgb(colour.r, colour.g, colour.b),
            );
        }

        marks.push((plate, Mark::People));
        left = plate.max.x + gap;
    }

    if described {
        let side = described_side;
        let spot =
            Rect::from_min_size(egui::pos2(left, well.max.y - pad - side), Vec2::splat(side));
        painter.rect_filled(spot, CornerRadius::same(2), Color32::from_black_alpha(120));
        let stroke = Stroke::new((size * 0.2).max(1.0), Color32::from_gray(225));
        let centre = spot.center();
        for (line, reach) in [(-1.0f32, 0.6f32), (0.0, 0.6), (1.0, 0.1)] {
            let y = centre.y + line * size * 0.42;
            painter.line_segment(
                [
                    egui::pos2(centre.x - size * 0.6, y),
                    egui::pos2(centre.x + size * reach, y),
                ],
                stroke,
            );
        }

        marks.push((spot, Mark::Described));
    }

    // The label goes in the corner as its own colour, never the palette's —
    // red has to look red in every theme or the word and the colour stop
    // agreeing.
    if let Some(swatch) = organisation.label.color() {
        let side = size * 2.0;
        let spot = Rect::from_min_size(
            egui::pos2(well.max.x - pad - side, well.min.y + pad),
            Vec2::splat(side),
        );
        painter.rect_filled(spot, CornerRadius::same(2), Color32::from_black_alpha(120));
        painter.rect_filled(
            spot.shrink(1.5),
            CornerRadius::same(2),
            Color32::from_rgb(swatch.r, swatch.g, swatch.b),
        );
        marks.push((spot, Mark::Label(organisation.label)));
    }

    if organisation.flag == Flag::Picked {
        let side = size * 2.0;
        let spot = Rect::from_min_size(
            egui::pos2(well.min.x + pad, well.min.y + pad),
            Vec2::splat(side),
        );
        painter.rect_filled(spot, CornerRadius::same(2), Color32::from_black_alpha(120));
        // A tick, drawn for the same reason as the star.
        let centre = spot.center();
        let arm = side * 0.28;
        painter.add(egui::Shape::line(
            vec![
                egui::pos2(centre.x - arm, centre.y),
                egui::pos2(centre.x - arm * 0.25, centre.y + arm * 0.8),
                egui::pos2(centre.x + arm, centre.y - arm * 0.7),
            ],
            Stroke::new((size * 0.28).max(1.5), color(palette.accent)),
        ));
        marks.push((spot, Mark::Picked));
    }

    marks
}

/// What a mark on a tile stands for. The words are the window's to choose —
/// it knows the keys and the names — so this says only which mark it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// The pin: a position worth a second look.
    Position(Verdict),
    /// The row of dots: who is on it.
    People,
    /// The lines of text: it has a title and a description.
    Described,
    Rating(u8),
    Label(photosite_core::domain::ColorLabel),
    Picked,
}

/// A person's dot, raised a little off the plate: a shadow under it, the
/// colour lighter towards the top left where the light falls, and a glint.
/// A hint of relief and no more — the colour is what says who it is, and a
/// dot shaded into a marble would be a different colour on every side.
pub fn bead(painter: &egui::Painter, centre: egui::Pos2, radius: f32, colour: Color32) {
    painter.circle_filled(
        centre + Vec2::new(0.0, radius * 0.16),
        radius,
        Color32::from_black_alpha(130),
    );
    painter.circle_filled(centre, radius, colour.lerp_to_gamma(Color32::BLACK, 0.16));
    painter.circle_filled(
        centre - Vec2::splat(radius * 0.1),
        radius * 0.86,
        colour.lerp_to_gamma(Color32::WHITE, 0.08),
    );
    painter.circle_filled(
        centre - Vec2::new(radius * 0.3, radius * 0.34),
        radius * 0.34,
        Color32::from_white_alpha(90),
    );
}

/// Draws the slide and returns the rectangle the photograph belongs in.
pub fn slide(
    painter: &egui::Painter,
    rect: Rect,
    palette: &Palette,
    gallery: &Gallery,
    name: &str,
    selected: bool,
    hovered: bool,
) -> Rect {
    let radius = CornerRadius::same(2);
    let tile = color(palette.tile);
    let fill = if selected {
        tile.lerp_to_gamma(color(palette.accent), 0.22)
    } else if hovered {
        tile.lerp_to_gamma(color(palette.bevel_light), 0.35)
    } else {
        tile
    };
    painter.rect_filled(rect, radius, fill);

    // One pixel of light at the top and left, one pixel of shadow at the
    // bottom and right. More would make a button of it.
    for (from, to, line) in [
        (
            rect.left_top() + Vec2::new(1.0, 0.5),
            rect.right_top() + Vec2::new(-1.0, 0.5),
            palette.bevel_light,
        ),
        (
            rect.left_top() + Vec2::new(0.5, 1.0),
            rect.left_bottom() + Vec2::new(0.5, -1.0),
            palette.bevel_light,
        ),
        (
            rect.left_bottom() + Vec2::new(1.0, -0.5),
            rect.right_bottom() + Vec2::new(-1.0, -0.5),
            palette.bevel_dark,
        ),
        (
            rect.right_top() + Vec2::new(-0.5, 1.0),
            rect.right_bottom() + Vec2::new(-0.5, -1.0),
            palette.bevel_dark,
        ),
    ] {
        painter.line_segment([from, to], Stroke::new(1.0, color(line)));
    }

    if selected {
        painter.rect(
            rect,
            radius,
            Color32::TRANSPARENT,
            Stroke::new(1.0, color(palette.accent)),
            StrokeKind::Inside,
        );
    }

    let inner = rect.shrink(gallery.tile_padding as f32);
    let strip_height = caption_height(gallery);
    let well = Rect::from_min_max(
        inner.min,
        egui::pos2(inner.max.x, inner.max.y - strip_height),
    );
    painter.rect_filled(well, CornerRadius::same(1), color(palette.well));

    if !gallery.show_captions {
        return well;
    }

    let strip = Rect::from_min_max(egui::pos2(inner.min.x, well.max.y + 2.0), inner.max);
    painter.rect_filled(
        strip,
        CornerRadius::same(1),
        if selected {
            color(palette.caption).lerp_to_gamma(color(palette.accent), 0.30)
        } else {
            color(palette.caption)
        },
    );

    // One line with an ellipsis, not a wrap: the name has to stay on the
    // strip.
    let text = if selected { palette.text } else { palette.dim };
    let mut job = egui::text::LayoutJob::simple_singleline(
        name.to_owned(),
        FontId::proportional(11.0),
        color(text),
    );
    job.wrap = egui::text::TextWrapping {
        max_width: strip.width(),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let galley = painter.layout_job(job);
    let at = egui::pos2(
        strip.center().x - galley.size().x * 0.5,
        strip.center().y - galley.size().y * 0.5,
    );
    painter.galley(at, galley, color(text));

    well
}

/// A rectangle for an image of the given aspect ratio, inscribed in the
/// middle of the area.
pub fn fit(area: Rect, size: [usize; 2]) -> Rect {
    let (w, h) = (size[0].max(1) as f32, size[1].max(1) as f32);
    let scale = (area.width() / w).min(area.height() / h);
    Rect::from_center_size(area.center(), Vec2::new(w * scale, h * scale))
}

#[cfg(test)]
mod tests {
    use super::*;
    use photosite_core::theme::THEMES;

    #[test]
    fn converting_a_colour_loses_nothing() {
        for theme in THEMES {
            let converted = color(theme.palette.accent);
            let original = theme.palette.accent;
            assert_eq!(
                (converted.r(), converted.g(), converted.b()),
                (original.r, original.g, original.b)
            );
        }
    }

    /// Disabled text is not drawn by our palette but by egui: it takes the
    /// text colour and blends it toward `noninteractive.weak_bg_fill`. So
    /// this test works out what actually appears on screen and measures that.
    ///
    /// Without it, "the disabled button is unreadable" is something found by
    /// eye, and that is exactly the hunting we are trying to avoid.
    #[test]
    fn disabled_text_stays_legible_even_after_egui() {
        for theme in THEMES {
            let p = &theme.palette;
            let mut style = egui::Style {
                visuals: if theme.dark {
                    egui::Visuals::dark()
                } else {
                    egui::Visuals::light()
                },
                ..Default::default()
            };
            style.visuals.widgets.noninteractive.weak_bg_fill = color(p.panel);

            let result = style.visuals.gray_out(color(p.text));
            let as_colour = photosite_core::theme::Color {
                r: result.r(),
                g: result.g(),
                b: result.b(),
            };
            let ratio = photosite_core::theme::contrast(as_colour, p.panel);
            assert!(
                ratio >= 2.0,
                "{}: disabled text comes out at contrast {ratio:.2} ({} on {})",
                theme.id,
                as_colour.to_hex(),
                p.panel.to_hex()
            );
        }
    }

    #[test]
    fn tile_height_follows_the_settings() {
        let mut gallery = Gallery::default();
        let with = tile_height(&gallery);
        gallery.show_captions = false;
        let without = tile_height(&gallery);
        assert!(
            without < with,
            "without captions the tile has to be shorter: {without} against {with}"
        );

        gallery.show_captions = true;
        gallery.tile_size *= 2.0;
        assert!(tile_height(&gallery) > with);
    }

    /// The grip is drawn where the toolkit drew the handle: at the top when
    /// nothing has been scrolled, flush with the bottom at the end, and
    /// never shorter than a hand can take hold of.
    #[test]
    fn the_grip_stands_where_the_handle_is() {
        // Half of it in view: a handle half the track long.
        assert_eq!(handle_on_track(200.0, 400.0, 0.0, 32.0), Some((0.0, 100.0)));
        assert_eq!(
            handle_on_track(200.0, 400.0, 200.0, 32.0),
            Some((100.0, 100.0))
        );
        assert_eq!(
            handle_on_track(200.0, 400.0, 100.0, 32.0),
            Some((50.0, 100.0))
        );

        // Five thousand photographs: the handle stops shrinking.
        let (from, length) = handle_on_track(600.0, 600_000.0, 599_400.0, 32.0).unwrap();
        assert_eq!(length, 32.0);
        assert_eq!(from + length, 600.0);
    }

    #[test]
    fn there_is_no_grip_when_everything_fits() {
        assert_eq!(handle_on_track(600.0, 600.0, 0.0, 32.0), None);
        assert_eq!(handle_on_track(600.0, 200.0, 0.0, 32.0), None);
    }
}
