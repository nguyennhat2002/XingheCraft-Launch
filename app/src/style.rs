use eframe::egui::{self, *};
use std::sync::Arc;

pub const HEADER: f32 = 48.0;
pub const FOOTER: f32 = 34.0;
pub const CONTROL: f32 = 34.0;
pub const CARD_HEIGHT: f32 = 314.0;
pub const CARD_MIN: f32 = 320.0;

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub well: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub faint: Color32,
    pub line: Color32,
    pub strong: Color32,
    pub accent: Color32,
    pub blue: Color32,
    pub inverted: Color32,
    pub on_inverted: Color32,
    pub error: Color32,
    pub good: Color32,
}

pub fn rgb(v: u32) -> Color32 {
    Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

impl Palette {
    pub fn get(ctx: &Context) -> Self {
        if ctx.style().visuals.dark_mode {
            Self {
                bg: rgb(0x121316),
                well: rgb(0x060607),
                text: rgb(0xf2f1ee),
                muted: rgb(0xa0a0a0),
                faint: rgb(0x929397),
                line: rgb(0x343437),
                strong: rgb(0x6c6c6d),
                accent: rgb(0x74aaff),
                blue: rgb(0x2d81ff),
                inverted: Color32::WHITE,
                on_inverted: rgb(0x0b0b0c),
                error: rgb(0xff827a),
                good: rgb(0x3fd6b8),
            }
        } else {
            Self {
                bg: rgb(0xf2f1ee),
                well: rgb(0xe9e8e4),
                text: rgb(0x101014),
                muted: rgb(0x666669),
                faint: rgb(0x727373),
                line: rgb(0xcececb),
                strong: rgb(0x999997),
                accent: rgb(0x1659c4),
                blue: rgb(0x2d81ff),
                inverted: rgb(0x101014),
                on_inverted: rgb(0xf2f1ee),
                error: rgb(0xb3261e),
                good: rgb(0x0a7563),
            }
        }
    }
}

pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}
pub fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let fallbacks = fonts.families[&FontFamily::Proportional].clone();
    for (name, bytes, family) in [
        (
            "body",
            include_bytes!("../assets/fonts/Inter-Regular.ttf").as_slice(),
            FontFamily::Proportional,
        ),
        (
            "medium",
            include_bytes!("../assets/fonts/Inter-Medium.ttf").as_slice(),
            FontFamily::Name("medium".into()),
        ),
        (
            "display",
            include_bytes!("../assets/fonts/Archivo-Display.ttf").as_slice(),
            FontFamily::Name("display".into()),
        ),
        (
            "mono",
            include_bytes!("../assets/fonts/GeistMono-Medium.ttf").as_slice(),
            FontFamily::Monospace,
        ),
        (
            "mono-bold",
            include_bytes!("../assets/fonts/GeistMono-Bold.ttf").as_slice(),
            FontFamily::Name("mono-bold".into()),
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(bytes)));
        let mut stack = vec![name.to_string()];
        stack.extend(fallbacks.clone());
        fonts.families.insert(family, stack);
    }
    // The Windows font is a local fallback, not a redistributed asset.
    for path in [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\YuGothM.ttc",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            let name = format!("system-{}", fonts.font_data.len());
            fonts
                .font_data
                .insert(name.clone(), Arc::new(FontData::from_owned(bytes)));
            for stack in fonts.families.values_mut() {
                stack.push(name.clone());
            }
        }
    }
    ctx.set_fonts(fonts);
}

pub fn apply(ctx: &Context, choice: &str) {
    let dark = match choice {
        "dark" => true,
        "light" => false,
        _ => crate::desktop::system_dark(),
    };
    ctx.set_visuals(if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    });
    let p = Palette::get(ctx);
    ctx.style_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 6.0);
        s.spacing.button_padding = vec2(12.0, 6.0);
        s.spacing.interact_size.y = CONTROL;
        s.spacing.icon_spacing = 10.0;
        s.spacing.scroll.bar_width = 3.0;
        s.spacing.scroll.floating = true;
        s.text_styles = [
            (TextStyle::Heading, display(24.0)),
            (TextStyle::Body, FontId::proportional(14.0)),
            (
                TextStyle::Button,
                FontId::new(13.0, FontFamily::Name("medium".into())),
            ),
            (TextStyle::Small, FontId::proportional(12.0)),
            (TextStyle::Monospace, mono(11.0)),
        ]
        .into();
        let v = &mut s.visuals;
        v.panel_fill = p.bg;
        v.window_fill = p.bg;
        v.extreme_bg_color = p.well;
        v.widgets.noninteractive.bg_fill = p.well;
        v.widgets.inactive.bg_fill = p.well;
        v.faint_bg_color = p.well;
        v.override_text_color = Some(p.text);
        v.hyperlink_color = p.accent;
        v.window_corner_radius = CornerRadius::ZERO;
        v.menu_corner_radius = CornerRadius::ZERO;
        v.window_stroke = Stroke::new(1.0_f32, p.strong);
        v.selection.bg_fill = p.blue;
        v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::ZERO;
            w.expansion = 0.0;
            w.bg_fill = p.bg;
            w.weak_bg_fill = p.bg;
            w.bg_stroke = Stroke::new(1.0_f32, p.line);
            w.fg_stroke = Stroke::new(1.0_f32, p.text);
        }
        v.widgets.hovered.weak_bg_fill = p.well;
        v.widgets.hovered.bg_fill = p.well;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.strong);
        v.widgets.active.bg_stroke = Stroke::new(1.5_f32, p.accent);
        v.widgets.open.bg_fill = p.well;
        v.warn_fg_color = rgb(0xa06a10);
        v.error_fg_color = p.error;
    });
}

pub fn hud(text: &str, color: Color32, bold: bool) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        &text.to_uppercase(),
        0.0,
        TextFormat {
            font_id: FontId::new(
                11.0,
                if bold {
                    FontFamily::Name("mono-bold".into())
                } else {
                    FontFamily::Monospace
                },
            ),
            extra_letter_spacing: if bold { 1.32 } else { 1.65 },
            color,
            ..Default::default()
        },
    );
    job
}

pub fn paint_hud(ui: &Ui, pos: Pos2, text: &str, color: Color32) {
    let galley = ui.fonts(|f| f.layout_job(hud(text, color, false)));
    ui.painter().galley(pos, galley, color);
}

pub fn button(ui: &mut Ui, text: &str, width: f32, primary: bool) -> Response {
    let p = Palette::get(ui.ctx());
    ui.add_sized(
        [width, CONTROL],
        Button::new(hud(
            text,
            if primary { p.on_inverted } else { p.text },
            true,
        ))
        .fill(if primary { p.inverted } else { p.bg })
        .stroke(Stroke::new(
            1.0_f32,
            if primary { p.inverted } else { p.strong },
        )),
    )
}

#[derive(Clone, Copy)]
pub enum Glyph {
    Settings,
    Refresh,
    Grid,
    List,
    Close,
    Minimize,
    Maximize,
    Back,
    External,
    Folder,
    More,
    Star,
}

pub fn icon_button(ui: &mut Ui, icon: Glyph, label: &str, size: Vec2, active: bool) -> Response {
    let p = Palette::get(ui.ctx());
    let response = ui
        .add_sized(
            size,
            Button::new("")
                .fill(if active { p.inverted } else { p.bg })
                .stroke(Stroke::new(1.0_f32, p.line)),
        )
        .on_hover_text(label);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    glyph(
        ui.painter(),
        response.rect.center(),
        16.0,
        icon,
        if active { p.on_inverted } else { p.muted },
    );
    response
}

pub fn glyph(p: &Painter, center: Pos2, size: f32, icon: Glyph, color: Color32) {
    let s = size / 16.0;
    let point = |x: f32, y: f32| center + vec2(x, y) * s;
    let stroke = Stroke::new(s.max(1.0), color);
    let line =
        |a: (f32, f32), b: (f32, f32)| p.line_segment([point(a.0, a.1), point(b.0, b.1)], stroke);
    match icon {
        Glyph::Close => {
            line((-5.0, -5.0), (5.0, 5.0));
            line((-5.0, 5.0), (5.0, -5.0));
        }
        Glyph::Minimize => {
            line((-5.0, 0.0), (5.0, 0.0));
        }
        Glyph::Maximize => {
            p.rect_stroke(
                Rect::from_center_size(center, vec2(9.0, 9.0) * s),
                0,
                stroke,
                StrokeKind::Inside,
            );
        }
        Glyph::List => {
            for y in [-5.0, 0.0, 5.0] {
                line((-6.0, y), (6.0, y));
            }
        }
        Glyph::Grid => {
            for x in [-5.0, 2.0] {
                for y in [-5.0, 2.0] {
                    p.rect_filled(
                        Rect::from_min_size(point(x, y), vec2(4.5, 4.5) * s),
                        0,
                        color,
                    );
                }
            }
        }
        Glyph::More => {
            for x in [-4.0, 0.0, 4.0] {
                p.circle_filled(point(x, 0.0), 0.8 * s, color);
            }
        }
        Glyph::Settings => {
            p.circle_stroke(center, 4.0 * s, stroke);
            p.circle_stroke(center, 1.5 * s, stroke);
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::TAU / 8.0;
                let d = vec2(a.cos(), a.sin());
                p.line_segment([center + d * 5.0 * s, center + d * 7.0 * s], stroke);
            }
        }
        Glyph::Refresh => {
            let pts: Vec<_> = (0..24)
                .map(|i| {
                    let a = -1.4 + i as f32 / 23.0 * 5.3;
                    center + vec2(a.cos(), a.sin()) * 5.3 * s
                })
                .collect();
            p.add(Shape::line(pts, stroke));
            line((1.0, -8.0), (1.0, -3.0));
            line((1.0, -3.0), (-3.0, -4.0));
        }
        Glyph::Back => {
            line((6.0, 0.0), (-6.0, 0.0));
            line((-6.0, 0.0), (-1.0, -5.0));
            line((-6.0, 0.0), (-1.0, 5.0));
        }
        Glyph::External => {
            line((-4.0, 4.0), (5.0, -5.0));
            line((0.0, -5.0), (5.0, -5.0));
            line((5.0, -5.0), (5.0, 0.0));
        }
        Glyph::Folder => {
            p.rect_stroke(
                Rect::from_center_size(point(0.0, 1.0), vec2(13.0, 9.0) * s),
                0,
                stroke,
                StrokeKind::Inside,
            );
            line((-6.0, -3.0), (-6.0, -6.0));
            line((-6.0, -6.0), (-1.0, -6.0));
            line((-1.0, -6.0), (1.0, -3.0));
        }
        Glyph::Star => {
            let pts: Vec<_> = (0..8)
                .map(|i| {
                    let a = i as f32 * std::f32::consts::TAU / 8.0;
                    center + vec2(a.cos(), a.sin()) * if i % 2 == 0 { 7.0 * s } else { 2.0 * s }
                })
                .collect();
            p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
        }
    }
}

pub fn app_icon(p: &Painter, rect: Rect, color: [u8; 3], index: usize) {
    let color = Color32::from_rgb(color[0], color[1], color[2]);
    p.rect_filled(
        rect.translate(vec2(0.0, 2.0)),
        12,
        Color32::from_black_alpha(24),
    );
    p.rect_filled(rect, 12, color);
    let r = rect.shrink(rect.width() * 0.23);
    let white = Color32::from_rgb(250, 249, 246);
    let stroke = Stroke::new(rect.width() / 24.0, white);
    match index % 6 {
        0 => {
            p.circle_stroke(r.center(), r.width() * 0.39, stroke);
            p.line_segment(
                [
                    r.center() + vec2(6.0, 6.0),
                    r.right_bottom() + vec2(2.0, 2.0),
                ],
                stroke,
            );
            p.circle_filled(r.center(), 2.0, white);
        }
        1 => {
            p.rect_stroke(r, 1, stroke, StrokeKind::Inside);
            p.line_segment(
                [
                    pos2(r.center().x, r.bottom()),
                    pos2(r.center().x, r.bottom() + 6.0),
                ],
                stroke,
            );
            p.line_segment(
                [
                    pos2(r.center().x - 7.0, r.bottom() + 6.0),
                    pos2(r.center().x + 7.0, r.bottom() + 6.0),
                ],
                stroke,
            );
            for n in 0..3 {
                let x = r.left() + 6.0 + n as f32 * 6.0;
                p.line_segment(
                    [
                        pos2(x, r.bottom() - 5.0),
                        pos2(x, r.bottom() - 10.0 - n as f32 * 4.0),
                    ],
                    stroke,
                );
            }
        }
        2 => {
            p.rect_stroke(r, 2, stroke, StrokeKind::Inside);
            p.add(Shape::convex_polygon(
                vec![
                    r.center() + vec2(-4.0, -7.0),
                    r.center() + vec2(7.0, 0.0),
                    r.center() + vec2(-4.0, 7.0),
                ],
                white,
                Stroke::NONE,
            ));
        }
        3 => {
            p.rect_stroke(r, 0, stroke, StrokeKind::Inside);
            for i in 1..3 {
                let t = i as f32 / 3.0;
                p.line_segment(
                    [
                        r.left_top() + vec2(r.width() * t, 0.0),
                        r.left_bottom() + vec2(r.width() * t, 0.0),
                    ],
                    stroke,
                );
                p.line_segment(
                    [
                        r.left_top() + vec2(0.0, r.height() * t),
                        r.right_top() + vec2(0.0, r.height() * t),
                    ],
                    stroke,
                );
            }
        }
        4 => {
            p.rect_stroke(r, 0, stroke, StrokeKind::Inside);
            for y in [7.0, 13.0, 19.0] {
                p.line_segment(
                    [r.left_top() + vec2(5.0, y), r.right_top() + vec2(-5.0, y)],
                    stroke,
                );
            }
        }
        _ => {
            glyph(p, r.center(), r.width(), Glyph::Star, white);
        }
    }
}

pub fn section(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
    let p = Palette::get(ui.ctx());
    Frame::new()
        .stroke(Stroke::new(1.0_f32, p.line))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(title).font(display(17.0)));
            ui.add_space(8.0);
            add(ui);
        });
    ui.add_space(8.0);
}
