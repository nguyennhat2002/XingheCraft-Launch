use eframe::egui::epaint::{Mesh, Vertex, WHITE_UV};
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
    pub surface: Color32,
    pub surface_hi: Color32,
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

fn luminance(color: Color32) -> f32 {
    let channel = |value: u8| {
        let value = value as f32 / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

fn contrast(foreground: Color32, background: Color32) -> f32 {
    let foreground = luminance(foreground);
    let background = luminance(background);
    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05)
}

pub fn readable_color(color: Color32, background: Color32, fallback: Color32) -> Color32 {
    let color = Color32::from_rgb(color.r(), color.g(), color.b());
    if contrast(color, background) >= 4.5 {
        return color;
    }
    let mut low = 0.0;
    let mut high = 1.0;
    for _ in 0..12 {
        let mid = (low + high) * 0.5;
        if contrast(color.lerp_to_gamma(fallback, mid), background) >= 4.5 {
            high = mid;
        } else {
            low = mid;
        }
    }
    color.lerp_to_gamma(fallback, high)
}

impl Palette {
    pub fn dark() -> Self {
        Self {
            bg: rgb(0x070B18),
            well: rgb(0x0A1226),
            surface: rgb(0x0C162B),
            surface_hi: rgb(0x111F39),
            text: rgb(0xF2F7FF),
            muted: rgb(0xA9B8D4),
            faint: rgb(0x8294B3),
            line: rgb(0x273656),
            strong: rgb(0x49648F),
            accent: rgb(0x67E8F9),
            blue: rgb(0x38BDF8),
            inverted: rgb(0x67E8F9),
            on_inverted: rgb(0x06101F),
            error: rgb(0xFF8FA3),
            good: rgb(0x5EEAD4),
        }
    }

    pub fn light() -> Self {
        Self {
            bg: rgb(0xF3F7FF),
            well: rgb(0xE8EEFA),
            surface: rgb(0xFFFFFF),
            surface_hi: rgb(0xF7FAFF),
            text: rgb(0x101B33),
            muted: rgb(0x4D6285),
            faint: rgb(0x566980),
            line: rgb(0xC9D6EE),
            strong: rgb(0x91A6C9),
            accent: rgb(0x0E7490),
            blue: rgb(0x0284C7),
            inverted: rgb(0x15264B),
            on_inverted: rgb(0xF7FBFF),
            error: rgb(0xB42345),
            good: rgb(0x0F766E),
        }
    }

    pub fn get(ctx: &Context) -> Self {
        if ctx.style().visuals.dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }
}

pub fn galaxy_background(dark: bool) -> ColorImage {
    let bytes: &[u8] = if dark {
        include_bytes!("../assets/images/galaxy-nebula-dark.png")
    } else {
        include_bytes!("../assets/images/galaxy-nebula-light.png")
    };
    let image = image::load_from_memory(bytes).expect("static Galaxy background must decode");
    let rgba = image.to_rgba8();
    ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    )
}

pub fn logo_image() -> ColorImage {
    let image = image::load_from_memory(include_bytes!("../assets/images/xinghe-logo-blue.png"))
        .expect("static Xinghe logo must decode")
        .to_rgba8();
    ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    )
}

fn logo_texture_id() -> Id {
    Id::new("xinghe-brand-logo-texture")
}

fn logo_texture(ctx: &Context) -> TextureHandle {
    if let Some(texture) = ctx.data(|data| data.get_temp::<TextureHandle>(logo_texture_id())) {
        return texture;
    }
    let texture = ctx.load_texture("xinghe-logo-blue", logo_image(), TextureOptions::LINEAR);
    ctx.data_mut(|data| data.insert_temp(logo_texture_id(), texture.clone()));
    texture
}

pub fn paint_logo(painter: &Painter, center: Pos2, width: f32) {
    let texture = logo_texture(painter.ctx());
    let [image_width, image_height] = texture.size();
    let height = width * image_height as f32 / image_width as f32;
    painter.image(
        texture.id(),
        Rect::from_center_size(center, vec2(width, height)),
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

fn background_id(dark: bool) -> Id {
    Id::new(if dark {
        "xinghe-galaxy-background-dark"
    } else {
        "xinghe-galaxy-background-light"
    })
}

pub fn install_backgrounds(ctx: &Context) {
    let installed = ctx.data(|data| {
        data.get_temp::<TextureHandle>(background_id(true))
            .is_some()
            && data
                .get_temp::<TextureHandle>(background_id(false))
                .is_some()
    });
    if installed {
        return;
    }
    let dark = ctx.load_texture(
        "xinghe-galaxy-dark",
        galaxy_background(true),
        TextureOptions::LINEAR,
    );
    let light = ctx.load_texture(
        "xinghe-galaxy-light",
        galaxy_background(false),
        TextureOptions::LINEAR,
    );
    ctx.data_mut(|data| {
        data.insert_temp(background_id(true), dark);
        data.insert_temp(background_id(false), light);
    });
}

fn background_uv(viewport: Vec2, image: [f32; 2]) -> Rect {
    if viewport.x <= 0.0 || viewport.y <= 0.0 || image[0] <= 0.0 || image[1] <= 0.0 {
        return Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    }
    let viewport_aspect = viewport.x / viewport.y;
    let image_aspect = image[0] / image[1];
    if viewport_aspect > image_aspect {
        let height = image_aspect / viewport_aspect;
        let top = (1.0 - height) * 0.5;
        Rect::from_min_max(pos2(0.0, top), pos2(1.0, top + height))
    } else {
        let width = viewport_aspect / image_aspect;
        let left = (1.0 - width) * 0.5;
        Rect::from_min_max(pos2(left, 0.0), pos2(left + width, 1.0))
    }
}

pub fn paint_background(ctx: &Context) {
    install_backgrounds(ctx);
    let dark = ctx.style().visuals.dark_mode;
    let texture = ctx
        .data(|data| data.get_temp::<TextureHandle>(background_id(dark)))
        .expect("Galaxy background texture must be installed");
    let rect = ctx.screen_rect();
    let size = texture.size_vec2();
    ctx.layer_painter(LayerId::background()).image(
        texture.id(),
        rect,
        background_uv(rect.size(), [size.x, size.y]),
        Color32::WHITE,
    );
}

pub fn footer_fill(palette: Palette, dark: bool) -> Color32 {
    if dark {
        palette.well.gamma_multiply(0.92)
    } else {
        palette.well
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
    ctx.set_theme(match choice {
        "dark" => ThemePreference::Dark,
        "light" => ThemePreference::Light,
        _ => ThemePreference::System,
    });
    ctx.set_visuals_of(Theme::Dark, Visuals::dark());
    ctx.set_visuals_of(Theme::Light, Visuals::light());
    ctx.all_styles_mut(|s| {
        let p = if s.visuals.dark_mode {
            Palette::dark()
        } else {
            Palette::light()
        };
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
        v.panel_fill = Color32::TRANSPARENT;
        v.window_fill = p.surface;
        v.extreme_bg_color = p.surface_hi;
        v.widgets.noninteractive.bg_fill = p.surface;
        v.widgets.inactive.bg_fill = p.surface;
        v.faint_bg_color = p.surface_hi;
        v.override_text_color = Some(p.text);
        v.hyperlink_color = p.accent;
        v.window_corner_radius = CornerRadius::same(20);
        v.menu_corner_radius = CornerRadius::same(12);
        v.window_stroke = Stroke::new(1.0_f32, p.strong);
        v.selection.bg_fill = p.blue;
        v.selection.stroke = Stroke::new(1.0_f32, p.accent);
        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(10);
            w.expansion = 0.0;
            w.bg_fill = p.surface;
            w.weak_bg_fill = p.surface_hi;
            w.bg_stroke = Stroke::new(1.0_f32, p.line);
            w.fg_stroke = Stroke::new(1.0_f32, p.text);
        }
        v.widgets.hovered.weak_bg_fill = p.surface_hi;
        v.widgets.hovered.bg_fill = p.surface_hi;
        v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, p.strong);
        v.widgets.active.bg_stroke = Stroke::new(1.5_f32, p.accent);
        v.widgets.open.bg_fill = p.surface_hi;
        v.warn_fg_color = rgb(0xa06a10);
        v.error_fg_color = p.error;
    });
    install_backgrounds(ctx);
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

pub fn badge(ui: &mut Ui, rect: Rect, label: &str) {
    let p = Palette::get(ui.ctx());
    ui.painter().rect_filled(rect, 6, p.inverted);
    paint_hud(ui, rect.min + vec2(8.0, 4.0), label, p.on_inverted);
}

pub fn surface_frame(p: Palette) -> Frame {
    Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.line))
        .corner_radius(CornerRadius::same(18))
        .shadow(Shadow {
            offset: [0, 5],
            blur: 18,
            spread: 0,
            color: Color32::from_black_alpha(if p.bg.r() < 128 { 30 } else { 12 }),
        })
}

pub fn paint_surface(painter: &Painter, rect: Rect, p: Palette, hovered: bool) {
    painter.rect_filled(
        rect,
        CornerRadius::same(18),
        if hovered { p.surface_hi } else { p.surface },
    );
    painter.rect_stroke(
        rect,
        CornerRadius::same(18),
        Stroke::new(1.0_f32, if hovered { p.strong } else { p.line }),
        StrokeKind::Inside,
    );
    let inset = 20.0;
    painter.line_segment(
        [
            rect.left_top() + vec2(inset, 1.0),
            rect.right_top() + vec2(-inset, 1.0),
        ],
        Stroke::new(1.0_f32, p.strong.gamma_multiply(0.28)),
    );
}

pub fn paint_orbit(painter: &Painter, center: Pos2, radius: f32, p: Palette) {
    for (start, end, opacity) in [(-2.75, -0.35, 0.32), (-2.25, 0.15, 0.16)] {
        let points: Vec<_> = (0..40)
            .map(|index| {
                let angle = start + (end - start) * index as f32 / 39.0;
                center + vec2(angle.cos(), angle.sin()) * radius
            })
            .collect();
        painter.add(Shape::line(
            points,
            Stroke::new(1.0_f32, p.blue.gamma_multiply(opacity)),
        ));
    }
    let angle: f32 = -0.35;
    painter.circle_filled(
        center + vec2(angle.cos(), angle.sin()) * radius,
        2.2,
        p.accent.gamma_multiply(0.82),
    );
}

fn paint_gradient_rounded_rect(
    painter: &Painter,
    rect: Rect,
    radius: u8,
    left: Color32,
    right: Color32,
) {
    let radius = (radius as f32)
        .min(rect.width() * 0.5)
        .min(rect.height() * 0.5)
        .max(0.0);
    let steps = 6;
    let corners = [
        (
            rect.left_top() + vec2(radius, radius),
            std::f32::consts::PI,
            1.5 * std::f32::consts::PI,
        ),
        (
            rect.right_top() + vec2(-radius, radius),
            1.5 * std::f32::consts::PI,
            std::f32::consts::TAU,
        ),
        (
            rect.right_bottom() + vec2(-radius, -radius),
            0.0,
            0.5 * std::f32::consts::PI,
        ),
        (
            rect.left_bottom() + vec2(radius, -radius),
            0.5 * std::f32::consts::PI,
            std::f32::consts::PI,
        ),
    ];
    let mut boundary = Vec::new();
    for (center, start, end) in corners {
        for step in 0..=steps {
            let angle = start + (end - start) * step as f32 / steps as f32;
            boundary.push(center + vec2(angle.cos(), angle.sin()) * radius);
        }
    }
    let mut mesh = Mesh::default();
    mesh.vertices.push(Vertex {
        pos: rect.center(),
        uv: WHITE_UV,
        color: left.lerp_to_gamma(right, 0.5),
    });
    for pos in boundary {
        let t = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
        mesh.vertices.push(Vertex {
            pos,
            uv: WHITE_UV,
            color: left.lerp_to_gamma(right, t),
        });
    }
    let count = mesh.vertices.len() - 1;
    for index in 0..count {
        mesh.add_triangle(0, index as u32 + 1, ((index + 1) % count) as u32 + 1);
    }
    painter.add(Shape::mesh(mesh));
}

fn primary_button_stroke(p: Palette, focused: bool, pressed: bool) -> Stroke {
    if focused || pressed {
        Stroke::new(2.0_f32, p.on_inverted)
    } else {
        Stroke::new(1.0_f32, Color32::WHITE.gamma_multiply(0.14))
    }
}

pub fn focus_ring(ui: &Ui, rect: Rect) {
    let p = Palette::get(ui.ctx());
    ui.painter().rect_stroke(
        rect.expand(2.0),
        CornerRadius::same(12),
        Stroke::new(2.0_f32, p.accent),
        StrokeKind::Outside,
    );
}

pub fn button(ui: &mut Ui, text: &str, width: f32, primary: bool) -> Response {
    let p = Palette::get(ui.ctx());
    if !primary {
        let response = ui.add_sized(
            [width, CONTROL],
            Button::new(hud(text, p.text, true))
                .fill(p.surface)
                .stroke(Stroke::new(1.0_f32, p.strong))
                .corner_radius(CornerRadius::same(10)),
        );
        if response.has_focus() {
            focus_ring(ui, response.rect);
        }
        return response;
    }
    let enabled = ui.is_enabled();
    let response = ui.allocate_response(vec2(width, CONTROL), Sense::click());
    let hovered = response.hovered();
    let focused = response.has_focus();
    let pressed = response.is_pointer_button_down_on();
    if let Some(cursor) = ui.visuals().interact_cursor
        && hovered
    {
        ui.ctx().set_cursor_icon(cursor);
    }
    let (left, right, foreground) = if !enabled {
        (p.line, p.strong, p.muted)
    } else if p.bg.r() < 128 {
        if hovered {
            (p.accent, p.blue, p.on_inverted)
        } else {
            (p.blue, p.accent, p.on_inverted)
        }
    } else if hovered {
        (p.inverted, p.blue, p.on_inverted)
    } else {
        (
            p.inverted,
            p.inverted.lerp_to_gamma(p.blue, 0.72),
            p.on_inverted,
        )
    };
    paint_gradient_rounded_rect(ui.painter(), response.rect, 10, left, right);
    ui.painter().rect_stroke(
        response.rect,
        CornerRadius::same(10),
        primary_button_stroke(p, focused, pressed),
        StrokeKind::Inside,
    );
    if focused {
        focus_ring(ui, response.rect);
    }
    let mut label_job = hud(text, foreground, true);
    label_job.wrap = egui::text::TextWrapping::truncate_at_width((width - 24.0).max(1.0));
    let galley = ui.fonts(|fonts| fonts.layout_job(label_job));
    ui.painter().galley(
        response.rect.center() - galley.size() * 0.5,
        galley,
        foreground,
    );
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, text));
    if enabled {
        response.on_hover_text(text)
    } else {
        response.on_disabled_hover_text(text)
    }
}

#[derive(Clone, Copy)]
pub enum Glyph {
    Refresh,
    Grid,
    List,
    Close,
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
                .fill(if active { p.inverted } else { p.surface })
                .stroke(Stroke::new(1.0_f32, p.line))
                .corner_radius(CornerRadius::same(10)),
        )
        .on_hover_text(label);
    response.widget_info(|| WidgetInfo::labeled(WidgetType::Button, ui.is_enabled(), label));
    if response.has_focus() {
        focus_ring(ui, response.rect);
    }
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
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.line))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new(title).font(display(17.0)));
            ui.add_space(8.0);
            add(ui);
        });
    ui.add_space(8.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn composite(foreground: Color32, background: Color32) -> Color32 {
        let alpha = foreground.a() as f32 / 255.0;
        let channel =
            |front: u8, back: u8| (front as f32 + back as f32 * (1.0 - alpha)).round() as u8;
        Color32::from_rgb(
            channel(foreground.r(), background.r()),
            channel(foreground.g(), background.g()),
            channel(foreground.b(), background.b()),
        )
    }

    fn average_luminance(image: &ColorImage) -> f32 {
        image
            .pixels
            .iter()
            .map(|pixel| luminance(*pixel))
            .sum::<f32>()
            / image.pixels.len() as f32
    }

    #[test]
    fn brand_logo_preserves_the_wide_blue_x_spacecraft_artwork() {
        use sha2::{Digest, Sha256};

        let bytes = include_bytes!("../assets/images/xinghe-logo-blue.png");
        let digest = Sha256::digest(bytes);
        assert_eq!(
            format!("{digest:x}"),
            "34e7b93a049ddfbbea6c7f3865b575a26bb38563167d3bb97c9440535b615ef1"
        );
        let rgba = image::load_from_memory(bytes)
            .expect("static Xinghe logo must decode")
            .to_rgba8();
        assert!(
            rgba.pixels().all(|pixel| {
                pixel.0[3] <= 16 || pixel.0[0].max(pixel.0[1]).max(pixel.0[2]) > 8
            }),
            "the black background must be transparent"
        );
        let image = logo_image();
        let [width, height] = image.size;
        assert_eq!(image.size, [892, 553]);
        assert!(width as f32 / height as f32 > 1.5);
        assert!(image.pixels.iter().any(|pixel| pixel.a() == 0));
        assert!(image.pixels.iter().any(|pixel| {
            pixel.a() > 16 && pixel.b() > 128 && u16::from(pixel.b()) > u16::from(pixel.r()) * 5 / 4
        }));
        assert!(image.pixels.iter().any(|pixel| {
            pixel.a() > 16 && pixel.r() > 180 && pixel.g() > 180 && pixel.b() > 180
        }));
    }

    #[test]
    fn galaxy_palette_keeps_primary_and_secondary_text_readable() {
        for (name, palette) in [("dark", Palette::dark()), ("light", Palette::light())] {
            assert!(
                contrast(palette.text, palette.bg) >= 7.0,
                "{name} primary text contrast is too low"
            );
            assert!(
                contrast(palette.muted, palette.bg) >= 4.5,
                "{name} secondary text contrast is too low"
            );
            assert!(
                contrast(palette.accent, palette.bg) >= 4.5,
                "{name} accent contrast is too low"
            );
        }
    }

    #[test]
    fn footer_fill_keeps_dark_translucent_and_light_opaque() {
        let dark = footer_fill(Palette::dark(), true);
        assert_eq!(dark, Palette::dark().well.gamma_multiply(0.92));

        let light = footer_fill(Palette::light(), false);
        assert_eq!(light, Palette::light().well);
        assert_eq!(light.a(), 255);
    }

    #[test]
    fn galaxy_background_uv_covers_viewport_without_distortion() {
        let image = [1792.0, 1024.0];
        let exact = background_uv(vec2(1792.0, 1024.0), image);
        assert_eq!(exact, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)));

        let wide = background_uv(vec2(1600.0, 700.0), image);
        assert!((wide.width() - 1.0).abs() < 0.0001);
        assert!(wide.height() < 1.0);
        assert!((wide.center().y - 0.5).abs() < 0.0001);

        let tall = background_uv(vec2(720.0, 1000.0), image);
        assert!((tall.height() - 1.0).abs() < 0.0001);
        assert!(tall.width() < 1.0);
        assert!((tall.center().x - 0.5).abs() < 0.0001);
    }

    #[test]
    fn light_galaxy_nebula_is_warm_visible_and_keeps_a_light_center() {
        let image = galaxy_background(false);
        let total = image.pixels.len();
        let warm = image
            .pixels
            .iter()
            .filter(|pixel| {
                pixel.r() > pixel.b().saturating_add(24) && pixel.r() > pixel.g().saturating_add(8)
            })
            .count();
        let warm_ratio = warm as f32 / total as f32;
        assert!(
            warm_ratio >= 0.02,
            "Light nebula is not visibly warm: {:.2}% warm pixels",
            warm_ratio * 100.0
        );

        let [width, height] = image.size;
        let mut center_luminance = 0.0;
        let mut center_pixels = 0;
        for y in height / 4..height * 3 / 4 {
            for x in width / 4..width * 3 / 4 {
                center_luminance += luminance(image.pixels[y * width + x]);
                center_pixels += 1;
            }
        }
        center_luminance /= center_pixels as f32;
        assert!(
            center_luminance >= 0.85,
            "Light nebula center is too dark for UI text: {center_luminance:.3}"
        );
    }

    #[test]
    fn galaxy_surfaces_keep_primary_and_secondary_text_readable() {
        for (name, palette) in [("dark", Palette::dark()), ("light", Palette::light())] {
            assert!(
                contrast(palette.text, palette.surface) >= 7.0,
                "{name} primary text contrast on surfaces is too low"
            );
            assert!(
                contrast(palette.muted, palette.surface) >= 4.5,
                "{name} secondary text contrast on surfaces is too low"
            );
            assert!(
                contrast(palette.faint, palette.surface_hi) >= 4.5,
                "{name} HUD text contrast on raised surfaces is too low"
            );
        }
    }

    #[test]
    fn galaxy_chrome_text_is_readable_over_the_real_nebula() {
        for (name, palette, dark) in [
            ("dark", Palette::dark(), true),
            ("light", Palette::light(), false),
        ] {
            let image = galaxy_background(dark);
            let header = palette.well.gamma_multiply(0.90);
            let footer = footer_fill(palette, dark);
            for pixel in image.pixels {
                assert!(
                    contrast(palette.muted, composite(header, pixel)) >= 4.5,
                    "{name} header text contrast is too low"
                );
                assert!(
                    contrast(palette.faint, composite(footer, pixel)) >= 4.5,
                    "{name} footer text contrast is too low"
                );
            }
        }
    }

    #[test]
    fn readable_color_preserves_opacity_and_meets_text_contrast() {
        for palette in [Palette::dark(), Palette::light()] {
            for source in [rgb(0xFFFFFF), rgb(0x111827), rgb(0xE9D5FF), rgb(0x0F172A)] {
                for background in [palette.surface, palette.surface_hi] {
                    let adjusted = readable_color(source, background, palette.text);
                    assert_eq!(adjusted.a(), 255);
                    assert!(
                        contrast(adjusted, background) >= 4.5,
                        "adjusted color {adjusted:?} is not readable on {background:?}"
                    );
                }
            }
        }
    }

    fn render_primary_button_state(
        theme: &str,
        hovered: bool,
        focused: bool,
        pressed: bool,
        disabled: bool,
        interact_cursor: Option<CursorIcon>,
    ) -> (FullOutput, Rect) {
        let ctx = Context::default();
        install_fonts(&ctx);
        apply(&ctx, theme);
        ctx.style_mut(|style| {
            style.visuals.interact_cursor = interact_cursor;
            style.interaction.tooltip_delay = 0.0;
        });
        let max_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 100.0));
        let pointer = pos2(50.0, 17.0);
        let render_frame = |ctx: Context, pointer_down: bool| {
            let mut input = RawInput {
                screen_rect: Some(max_rect),
                ..RawInput::default()
            };
            if hovered || pointer_down {
                input.events.push(Event::PointerMoved(pointer));
            }
            if pointer_down {
                input.events.push(Event::PointerButton {
                    pos: pointer,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::default(),
                });
            }
            let mut button_rect = Rect::NOTHING;
            let output = ctx.run(input, |ctx| {
                let mut builder = UiBuilder::new().max_rect(max_rect);
                if disabled {
                    builder = builder.disabled();
                }
                let mut ui = Ui::new(ctx.clone(), Id::new("galaxy-primary-button-state"), builder);
                let response = button(&mut ui, "Restart required", 100.0, true);
                button_rect = response.rect;
                if focused {
                    response.request_focus();
                }
            });
            (output, button_rect)
        };

        let _ = render_frame(ctx.clone(), false);
        render_frame(ctx, pressed)
    }

    #[test]
    fn rendered_primary_button_focus_and_press_strokes_are_visible_on_actual_gradients() {
        for theme in ["dark", "light"] {
            for (state, hovered, focused, pressed) in [
                ("normal", false, false, false),
                ("hovered", true, false, false),
                ("focused", false, true, false),
                ("pressed", true, false, true),
            ] {
                let (output, button_rect) =
                    render_primary_button_state(theme, hovered, focused, pressed, false, None);
                let stroke = output
                    .shapes
                    .iter()
                    .find_map(|clipped| match &clipped.shape {
                        Shape::Rect(rect) if rect.rect == button_rect => Some(rect.stroke),
                        _ => None,
                    })
                    .expect("button stroke must be painted");
                let mesh = output
                    .shapes
                    .iter()
                    .find_map(|clipped| match &clipped.shape {
                        Shape::Mesh(mesh) => Some(mesh),
                        _ => None,
                    })
                    .expect("button gradient must be painted");
                let left = mesh
                    .vertices
                    .iter()
                    .min_by(|left, right| left.pos.x.total_cmp(&right.pos.x))
                    .expect("gradient must have a left edge")
                    .color;
                let right = mesh
                    .vertices
                    .iter()
                    .max_by(|left, right| left.pos.x.total_cmp(&right.pos.x))
                    .expect("gradient must have a right edge")
                    .color;

                assert_eq!(
                    stroke.width,
                    if focused || pressed { 2.0 } else { 1.0 },
                    "{theme} {state} button stroke width is wrong"
                );
                if focused || pressed {
                    assert!(
                        contrast(stroke.color, left) >= 3.0,
                        "{theme} {state} button stroke contrast is too low at the left gradient edge"
                    );
                    assert!(
                        contrast(stroke.color, right) >= 3.0,
                        "{theme} {state} button stroke contrast is too low at the right gradient edge"
                    );
                }
            }
        }
    }

    #[test]
    fn primary_button_honors_the_configured_hover_cursor() {
        let (output, _) = render_primary_button_state(
            "dark",
            true,
            false,
            false,
            false,
            Some(CursorIcon::PointingHand),
        );

        assert_eq!(output.platform_output.cursor_icon, CursorIcon::PointingHand);
    }

    #[test]
    fn disabled_primary_button_shows_the_full_label_tooltip() {
        let (output, _) = render_primary_button_state("dark", true, false, false, true, None);

        assert!(
            output.shapes.iter().any(|clipped| matches!(
                &clipped.shape,
                Shape::Text(text) if text.galley.job.text == "Restart required"
            )),
            "disabled button must show the full label in its tooltip"
        );
    }

    #[test]
    fn announcement_badge_text_is_readable_in_both_themes() {
        for (name, choice) in [("dark", "dark"), ("light", "light")] {
            let ctx = Context::default();
            install_fonts(&ctx);
            apply(&ctx, choice);
            let badge_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(64.0, 22.0));
            let output = ctx.run(RawInput::default(), |ctx| {
                let mut ui = Ui::new(
                    ctx.clone(),
                    Id::new(format!("galaxy-badge-{name}")),
                    UiBuilder::new()
                        .max_rect(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0))),
                );
                badge(&mut ui, badge_rect, "XINGHE");
            });

            let fill = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    Shape::Rect(rect) if rect.rect == badge_rect => Some(rect.fill),
                    _ => None,
                })
                .expect("badge fill must be painted");
            let foreground = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    Shape::Text(text) if text.galley.job.text == "XINGHE" => {
                        Some(text.galley.job.sections[0].format.color)
                    }
                    _ => None,
                })
                .expect("badge text must be painted");

            assert!(
                contrast(foreground, fill) >= 4.5,
                "{name} badge text contrast is too low"
            );
        }
    }

    #[test]
    fn primary_button_truncates_long_labels_inside_its_bounds() {
        let ctx = Context::default();
        install_fonts(&ctx);
        let output = ctx.run(RawInput::default(), |ctx| {
            let mut ui = Ui::new(
                ctx.clone(),
                Id::new("galaxy-button-overflow"),
                UiBuilder::new().max_rect(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 100.0))),
            );
            let response = button(&mut ui, "Restart required", 100.0, true);
            assert_eq!(response.rect.width(), 100.0);
        });

        let galley = output
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.job.text == "RESTART REQUIRED" => {
                    Some(&text.galley)
                }
                _ => None,
            })
            .expect("button label must be painted");

        assert_eq!(galley.rows.len(), 1);
        assert!(galley.elided);
        assert!(
            galley.size().x <= 100.0,
            "button label width {} exceeds its 100 px button",
            galley.size().x
        );
    }

    #[test]
    fn applying_a_theme_updates_both_galaxy_styles() {
        let ctx = Context::default();

        apply(&ctx, "dark");

        let dark = ctx.style_of(Theme::Dark);
        assert!(dark.visuals.dark_mode);
        assert_eq!(dark.visuals.window_fill, Palette::dark().surface);
        assert_eq!(dark.visuals.override_text_color, Some(Palette::dark().text));

        let light = ctx.style_of(Theme::Light);
        assert!(!light.visuals.dark_mode);
        assert_eq!(light.visuals.window_fill, Palette::light().surface);
        assert_eq!(
            light.visuals.override_text_color,
            Some(Palette::light().text)
        );

        ctx.set_theme(Theme::Light);
        assert!(!ctx.style().visuals.dark_mode);
        assert_eq!(ctx.style().visuals.window_fill, Palette::light().surface);
    }

    #[test]
    fn galaxy_backgrounds_decode_at_mockup_resolution_and_match_their_theme() {
        let dark = galaxy_background(true);
        let light = galaxy_background(false);

        for image in [&dark, &light] {
            assert_eq!(image.size, [1792, 1024]);
            assert_eq!(image.pixels.len(), 1792 * 1024);
            assert!(image.pixels.iter().all(|pixel| pixel.a() == 255));
            let first = image.pixels[0];
            assert!(image.pixels.iter().any(|pixel| *pixel != first));
        }
        assert!(average_luminance(&dark) < average_luminance(&light));
    }
}
