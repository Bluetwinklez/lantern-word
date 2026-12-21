// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! High-contrast visuals for native egui controls alongside the shared runtime theme.

use egui::{Color32, Context, Stroke, StrokeKind, Visuals};
use lantern::theme::Contrast;
use lantern::ui::runtime::env::system_appearance;

/// Use the system appearance reader already installed by the desktop and browser hosts.
/// Contrast is independent of the chosen light or dark interface theme.
pub(crate) fn system_high_contrast(ctx: &Context) -> bool {
    system_appearance(ctx).appearance.contrast.is_some_and(|contrast| contrast != Contrast::Standard)
}

struct ContrastColors {
    surface: Color32,
    ink: Color32,
    hover: Color32,
    pressed: Color32,
    accent: Color32,
    selection: Color32,
}

impl ContrastColors {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                surface: Color32::BLACK,
                ink: Color32::WHITE,
                hover: Color32::from_gray(24),
                pressed: Color32::from_gray(45),
                accent: Color32::from_rgb(126, 203, 255),
                selection: Color32::from_rgb(0, 47, 83),
            }
        } else {
            Self {
                surface: Color32::WHITE,
                ink: Color32::BLACK,
                hover: Color32::from_gray(239),
                pressed: Color32::from_gray(218),
                accent: Color32::from_rgb(0, 51, 128),
                selection: Color32::from_rgb(194, 225, 255),
            }
        }
    }
}

pub(crate) fn apply_high_contrast(visuals: &mut Visuals) {
    let colors = ContrastColors::new(visuals.dark_mode);
    visuals.panel_fill = colors.surface;
    visuals.window_fill = colors.surface;
    visuals.extreme_bg_color = colors.surface;
    visuals.faint_bg_color = colors.hover;
    visuals.text_edit_bg_color = Some(colors.surface);
    visuals.window_stroke = Stroke::new(1.0, colors.ink);
    visuals.hyperlink_color = colors.accent;
    visuals.selection.bg_fill = colors.selection;
    visuals.selection.stroke = Stroke::new(1.0, colors.ink);

    let widgets = &mut visuals.widgets;
    for (style, fill) in [
        (&mut widgets.noninteractive, colors.surface),
        (&mut widgets.inactive, colors.surface),
        (&mut widgets.hovered, colors.hover),
        (&mut widgets.active, colors.pressed),
        (&mut widgets.open, colors.pressed),
    ] {
        style.bg_fill = fill;
        style.weak_bg_fill = fill;
        style.bg_stroke.color = colors.ink;
        style.fg_stroke.color = colors.ink;
    }
    for style in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
        style.bg_stroke.width = style.bg_stroke.width.max(1.0);
    }
}

fn focus_strokes(dark: bool) -> [Stroke; 2] {
    let colors = ContrastColors::new(dark);
    [Stroke::new(2.0, colors.ink), Stroke::new(2.0, colors.surface)]
}

pub(crate) fn paint_focus_ring(ctx: &Context, dark: bool) {
    let Some(response) = ctx.memory(|memory| memory.focused()).and_then(|id| ctx.read_response(id)) else { return };
    if !response.enabled() || !response.has_focus() {
        return;
    }
    // The interaction rect is clipped to the control's visible area. Paint in its own layer so
    // the ring also follows overlays and can be occluded by anything above the control.
    let rect = response.interact_rect;
    let [outer, inner] = focus_strokes(dark);
    if rect.width() <= 2.0 * outer.width || rect.height() <= 2.0 * outer.width {
        return;
    }
    let painter = ctx.layer_painter(response.layer_id);
    painter.rect_stroke(rect, 3.0, outer, StrokeKind::Inside);
    painter.rect_stroke(rect.shrink(outer.width), 1.0, inner, StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lantern_word_doc::Rgb;
    use lantern_word_engine::cmd::accessibility::contrast_ratio;

    fn ratio(a: Color32, b: Color32) -> f64 {
        let rgb = |color: Color32| Rgb(color.r(), color.g(), color.b());
        assert_eq!(a.a(), 255);
        assert_eq!(b.a(), 255);
        contrast_ratio(rgb(a), rgb(b))
    }

    #[test]
    fn high_contrast_tokens_meet_text_control_and_focus_contrast() {
        for mut visuals in [Visuals::light(), Visuals::dark()] {
            apply_high_contrast(&mut visuals);
            let [outer, inner] = focus_strokes(visuals.dark_mode);
            assert!(outer.width >= 2.0 && inner.width >= 2.0);
            assert!(ratio(outer.color, inner.color) >= 3.0);

            let surface = visuals.panel_fill;
            for widget in [&visuals.widgets.inactive, &visuals.widgets.hovered, &visuals.widgets.active, &visuals.widgets.open] {
                assert!(ratio(widget.fg_stroke.color, widget.bg_fill) >= 7.0);
                assert!(ratio(widget.bg_stroke.color, surface) >= 3.0);
                assert!(widget.bg_stroke.width >= 1.0);
                assert!(ratio(outer.color, widget.bg_fill) >= 3.0);
            }
            for background in [surface, visuals.window_fill, visuals.extreme_bg_color, visuals.faint_bg_color] {
                assert!(ratio(visuals.widgets.noninteractive.fg_stroke.color, background) >= 7.0);
                assert!(ratio(visuals.hyperlink_color, background) >= 4.5);
                assert!(ratio(outer.color, background) >= 3.0);
            }
            assert!(ratio(visuals.widgets.inactive.fg_stroke.color, visuals.selection.bg_fill) >= 7.0);
        }
    }

    #[test]
    fn focus_ring_uses_both_strokes_on_the_focused_control() {
        let ctx = Context::default();
        let mut target = egui::Rect::NOTHING;
        let mut output = ctx.run_ui(egui::RawInput { focused: true, ..Default::default() }, |ui| {
            let button = ui.button("Target");
            target = button.interact_rect;
            button.request_focus();
            paint_focus_ring(ui.ctx(), false);
        });
        // egui panics if a frame's texture changes are dropped unapplied.
        output.textures_delta.clear();
        let [outer, inner] = focus_strokes(false);
        for (expected_rect, expected_stroke) in [(target, outer), (target.shrink(outer.width), inner)] {
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Rect(rect) if rect.rect == expected_rect && rect.stroke == expected_stroke)
            }));
        }
    }
}
