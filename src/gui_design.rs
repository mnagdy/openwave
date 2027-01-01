use eframe::egui::{self, Color32, FontId, Pos2, Rect, RichText, Stroke, Vec2};
use open_room::listening::{CurvePreset, Placement};
use open_room::measurement::PositionState;

pub const BLUE: Color32 = Color32::from_rgb(0, 110, 235);
pub const PARTIAL: Color32 = Color32::from_rgb(155, 107, 215);
pub const GREEN: Color32 = Color32::from_rgb(40, 160, 105);

pub fn secondary(ui: &egui::Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(168, 174, 185)
    } else {
        Color32::from_rgb(102, 109, 121)
    }
}

pub fn configure(ctx: &egui::Context) {
    // Read the font from the user's OS; never redistribute Apple's font files.
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(bytes) = std::fs::read("/System/Library/Fonts/SFNS.ttf") {
        fonts
            .font_data
            .insert("macOS system".into(), egui::FontData::from_owned(bytes));
        fonts
            .families
            .get_mut(&egui::FontFamily::Proportional)
            .unwrap()
            .insert(0, "macOS system".into());
    }
    let mut heading = egui::FontFamily::Proportional;
    if let Ok(bytes) = std::fs::read("/System/Library/Fonts/HelveticaNeue.ttc") {
        let mut data = egui::FontData::from_owned(bytes);
        data.index = 1; // Helvetica Neue Bold
        fonts.font_data.insert("Heading".into(), data);
        heading = egui::FontFamily::Name("Heading".into());
        let mut faces = fonts.families[&egui::FontFamily::Proportional].clone();
        faces.insert(0, "Heading".into());
        fonts.families.insert(heading.clone(), faces);
    }
    ctx.set_fonts(fonts);
    ctx.set_theme(egui::ThemePreference::System);
    for theme in [egui::Theme::Light, egui::Theme::Dark] {
        let dark = theme == egui::Theme::Dark;
        let mut style = (*ctx.style_of(theme)).clone();
        style.spacing.item_spacing = Vec2::new(8., 8.);
        style.spacing.button_padding = Vec2::new(12., 5.);
        style.spacing.interact_size.y = 28.;
        style.spacing.combo_width = 152.;
        style
            .text_styles
            .insert(egui::TextStyle::Heading, FontId::new(16., heading.clone()));
        for (kind, size) in [
            (egui::TextStyle::Body, 13.5),
            (egui::TextStyle::Button, 13.5),
            (egui::TextStyle::Small, 12.),
        ] {
            style.text_styles.insert(kind, FontId::proportional(size));
        }
        let v = &mut style.visuals;
        let shade = |d, l| Color32::from_gray(if dark { d } else { l });
        v.panel_fill = if dark {
            Color32::from_rgb(29, 30, 33)
        } else {
            Color32::from_rgb(246, 247, 249)
        };
        v.window_fill = if dark {
            Color32::from_rgb(41, 42, 46)
        } else {
            Color32::WHITE
        };
        v.faint_bg_color = if dark {
            Color32::from_rgb(49, 51, 56)
        } else {
            Color32::from_rgb(237, 239, 244)
        };
        v.extreme_bg_color = if dark {
            Color32::from_rgb(32, 33, 37)
        } else {
            Color32::from_rgb(248, 249, 251)
        };
        v.selection.bg_fill = BLUE;
        v.selection.stroke = Stroke::new(1_f32, Color32::WHITE);
        v.hyperlink_color = if dark {
            Color32::from_rgb(93, 176, 255)
        } else {
            Color32::from_rgb(0, 96, 204)
        };
        v.warn_fg_color = if dark {
            Color32::from_rgb(255, 186, 85)
        } else {
            Color32::from_rgb(157, 82, 0)
        };
        v.window_rounding = egui::Rounding::same(12.);
        v.widgets.noninteractive.fg_stroke.color = shade(239, 35);
        v.widgets.noninteractive.bg_stroke = Stroke::new(
            1_f32,
            if dark {
                Color32::from_rgb(61, 62, 67)
            } else {
                Color32::from_rgb(222, 224, 230)
            },
        );
        for (widget, fill) in [
            (&mut v.widgets.inactive, shade(62, 240)),
            (&mut v.widgets.hovered, shade(77, 228)),
            (&mut v.widgets.active, shade(86, 217)),
        ] {
            widget.rounding = egui::Rounding::same(7.);
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.fg_stroke.color = shade(250, 31);
            widget.bg_stroke = Stroke::new(0.7_f32, shade(83, 215));
            widget.expansion = 0.;
        }
        ctx.set_style_of(theme, style);
    }
}

pub fn card(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::none()
        .fill(ui.visuals().window_fill)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .rounding(14.)
        .inner_margin(egui::Margin::symmetric(18., 15.))
}

pub fn intro(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(RichText::new(title).heading().size(26.));
    ui.label(RichText::new(subtitle).color(secondary(ui)));
    ui.add_space(7.);
}

pub fn key(ui: &mut egui::Ui, color: Color32, name: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(10.), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 4., color);
    caption(ui, name);
}

pub fn caption(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).small().color(secondary(ui)));
}

#[derive(Clone, Copy)]
pub enum Symbol {
    Setup,
    Mic,
    Curve,
    Export,
    Player,
    Folder,
    Help,
    Audio,
}

fn symbol(ui: &egui::Ui, center: Pos2, icon: Symbol, color: Color32) {
    let p = ui.painter();
    let pt = |x, y| center + Vec2::new(x, y);
    let pen = Stroke::new(1.55_f32, color);
    let line = |a, b| {
        p.line_segment([a, b], pen);
    };
    let ring = |x, y, r| {
        p.circle_stroke(pt(x, y), r, pen);
    };
    let outline = |x, y, w, h, r| {
        p.rect_stroke(Rect::from_center_size(pt(x, y), Vec2::new(w, h)), r, pen);
    };
    match icon {
        Symbol::Setup => {
            for (x, y) in [(-3., -6.), (4., 0.), (-1., 6.)] {
                line(pt(-8., y), pt(x - 2., y));
                ring(x, y, 2.);
                line(pt(x + 2., y), pt(8., y));
            }
        }
        Symbol::Mic => {
            outline(0., -3., 6., 11., 3.);
            let arc = (0..=16)
                .map(|i| {
                    let a = i as f32 * std::f32::consts::PI / 16.;
                    pt(6. * a.cos(), -1. + 6. * a.sin())
                })
                .collect();
            p.add(egui::Shape::line(arc, pen));
            line(pt(0., 5.), pt(0., 8.));
            line(pt(-3.5, 8.), pt(3.5, 8.));
        }
        Symbol::Curve => {
            let points = (0..=32)
                .map(|i| {
                    let x = i as f32 / 2. - 8.;
                    pt(x, -4.8 * (x * 0.39).sin())
                })
                .collect();
            p.add(egui::Shape::line(points, Stroke::new(2_f32, color)));
        }
        Symbol::Export => {
            p.add(egui::Shape::line(
                vec![pt(-7., -1.), pt(-7., 7.), pt(7., 7.), pt(7., -1.)],
                pen,
            ));
            line(pt(0., 2.), pt(0., -8.));
            line(pt(-4., -4.), pt(0., -8.));
            line(pt(0., -8.), pt(4., -4.));
        }
        Symbol::Player => {
            outline(0., 0., 12., 17., 3.);
            ring(0., 3., 3.);
            p.circle_filled(pt(0., -4.), 1.3, color);
        }
        Symbol::Folder => {
            p.add(egui::Shape::closed_line(
                vec![
                    pt(-8., -6.),
                    pt(-2., -6.),
                    pt(0., -4.),
                    pt(8., -4.),
                    pt(8., 6.),
                    pt(-8., 6.),
                ],
                pen,
            ));
            line(pt(-8., -2.), pt(8., -2.));
        }
        Symbol::Help => {
            ring(0., 0., 8.);
            p.text(
                center,
                egui::Align2::CENTER_CENTER,
                "?",
                FontId::proportional(13.),
                color,
            );
        }
        Symbol::Audio => {
            for (x, h) in [(-8., 2.), (-4., 6.), (0., 3.), (4., 8.), (8., 2.)] {
                line(pt(x, -h), pt(x, h));
            }
        }
    }
}

pub fn nav(ui: &mut egui::Ui, icon: Symbol, name: &str, selected: bool) -> bool {
    let (rect, r) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.), egui::Sense::click());
    r.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            name,
        )
    });
    if selected || r.hovered() || r.has_focus() {
        ui.painter().rect_filled(
            rect,
            9.,
            if selected {
                BLUE
            } else {
                ui.visuals().widgets.inactive.bg_fill
            },
        );
    }
    let left = rect.left_center();
    symbol(
        ui,
        left + Vec2::new(21., 0.),
        icon,
        if selected {
            Color32::WHITE
        } else {
            ui.visuals().hyperlink_color
        },
    );
    ui.painter().text(
        left + Vec2::new(42., 0.),
        egui::Align2::LEFT_CENTER,
        name,
        FontId::proportional(14.),
        if selected {
            Color32::WHITE
        } else {
            ui.visuals().text_color()
        },
    );
    r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

pub fn section(ui: &mut egui::Ui, icon: Symbol, title: &str, detail: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(36.), egui::Sense::hover());
    let color = match icon {
        Symbol::Folder => Color32::from_rgb(123, 86, 225),
        Symbol::Mic | Symbol::Audio => Color32::from_rgb(0, 148, 144),
        _ => BLUE,
    };
    ui.painter().rect_filled(rect, 10., color);
    symbol(ui, rect.center(), icon, Color32::WHITE);
    ui.add_space(3.);
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 3.;
        ui.heading(title);
        caption(ui, detail);
    });
}

pub fn primary(ui: &mut egui::Ui, text: &str, enabled: bool) -> egui::Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(text).color(Color32::WHITE))
            .fill(BLUE)
            .stroke(Stroke::NONE),
    )
}
pub fn note(ui: &mut egui::Ui, title: &str, body: &str) {
    egui::Frame::none()
        .fill(ui.visuals().faint_bg_color)
        .rounding(9.)
        .inner_margin(14.)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong());
            ui.label(RichText::new(body).color(secondary(ui)));
        });
}

pub fn preset_tile(ui: &mut egui::Ui, preset: CurvePreset, selected: bool, width: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 88.), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), preset.name())
    });
    let painter = ui.painter();
    painter.rect(
        rect,
        9.,
        if selected {
            BLUE.gamma_multiply(0.15)
        } else if response.hovered() || response.has_focus() {
            ui.visuals().faint_bg_color
        } else {
            ui.visuals().window_fill
        },
        Stroke::new(
            if selected { 2_f32 } else { 1_f32 },
            if selected {
                BLUE
            } else {
                ui.visuals().widgets.noninteractive.bg_stroke.color
            },
        ),
    );
    painter.text(
        rect.min + Vec2::new(12., 17.),
        egui::Align2::LEFT_CENTER,
        preset.name(),
        FontId::proportional(14.),
        ui.visuals().text_color(),
    );
    let graph = Rect::from_min_max(
        rect.min + Vec2::new(12., 39.),
        rect.max - Vec2::new(12., 24.),
    );
    painter.line_segment(
        [
            Pos2::new(graph.left(), graph.center().y),
            Pos2::new(graph.right(), graph.center().y),
        ],
        ui.visuals().widgets.noninteractive.bg_stroke,
    );
    let points = preset
        .points()
        .iter()
        .map(|p| {
            Pos2::new(
                graph.left() + ((p.hz / 20.).log10() / 3.) as f32 * graph.width(),
                graph.center().y - p.db as f32 * graph.height() / 14.,
            )
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(2_f32, BLUE)));
    let bass = preset.levels()[0];
    painter.text(
        rect.min + Vec2::new(12., 74.),
        egui::Align2::LEFT_CENTER,
        format!("Bass {bass:+.0} dB"),
        FontId::proportional(11.),
        secondary(ui),
    );
    let keyboard = response.has_focus()
        && ui.input(|i| i.key_pressed(egui::Key::Enter) || i.key_pressed(egui::Key::Space));
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(preset.purpose())
        .clicked()
        || keyboard
}

pub fn sofa_map(
    ui: &mut egui::Ui,
    selected: &mut Placement,
    high: bool,
    states: &[PositionState; 13],
) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 260.), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 10., ui.visuals().extreme_bg_color);
    let text = secondary(ui);
    painter.text(
        rect.center_top() + Vec2::new(0., 17.),
        egui::Align2::CENTER_CENTER,
        "Top view  ·  Speakers in front",
        FontId::proportional(11.),
        text,
    );
    let sofa = Rect::from_center_size(
        rect.center() + Vec2::new(0., 18.),
        Vec2::new(rect.width() * 0.72, 102.),
    );
    painter.rect(
        sofa,
        14.,
        ui.visuals().faint_bg_color,
        ui.visuals().widgets.noninteractive.bg_stroke,
    );
    painter.rect(
        Rect::from_min_max(sofa.min + Vec2::new(8., 76.), sofa.max - Vec2::new(8., 8.)),
        6.,
        ui.visuals().widgets.inactive.bg_fill,
        ui.visuals().widgets.noninteractive.bg_stroke,
    );
    for x in [1., 2.] {
        let x = sofa.left() + sofa.width() * x / 3.;
        painter.line_segment(
            [
                Pos2::new(x, sofa.top() + 8.),
                Pos2::new(x, sofa.bottom() - 30.),
            ],
            ui.visuals().widgets.noninteractive.bg_stroke,
        );
    }
    for p in Placement::ALL {
        let [x, y, z] = p.axes();
        if p != Placement::Main && (z > 0.) != high {
            continue;
        }
        let centre = rect.center() + Vec2::new(x * rect.width() * 0.34, y * 78.);
        let state = states[p.number() - 1];
        let (color, description) = match state {
            PositionState::Empty => (secondary(ui), "Unmeasured"),
            PositionState::LeftOnly => (PARTIAL, "Right response missing"),
            PositionState::RightOnly => (PARTIAL, "Left response missing"),
            PositionState::Review => (ui.visuals().warn_fg_color, "Recorded · review inclusion"),
            PositionState::Included => (GREEN, "Both speakers included"),
        };
        let hit = Rect::from_center_size(centre, Vec2::splat(38.));
        let response = ui.interact(
            hit,
            ui.id().with(("point", p.number())),
            egui::Sense::click(),
        );
        if response.clicked() {
            *selected = p;
        }
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::WidgetType::SelectableLabel,
                ui.is_enabled(),
                *selected == p,
                format!("{} · {}", p.label(), description),
            )
        });
        if *selected == p {
            painter.circle_stroke(centre, 21., Stroke::new(2_f32, BLUE));
        }
        let filled = state != PositionState::Empty || *selected == p;
        let fill = if state != PositionState::Empty {
            color
        } else if *selected == p {
            BLUE
        } else {
            ui.visuals().window_fill
        };
        painter.circle(
            centre,
            16.,
            fill,
            Stroke::new(1.3_f32, if filled { fill } else { color }),
        );
        painter.text(
            centre,
            egui::Align2::CENTER_CENTER,
            p.number().to_string(),
            FontId::proportional(13.),
            if filled && !(state == PositionState::Review && ui.visuals().dark_mode) {
                Color32::WHITE
            } else {
                ui.visuals().text_color()
            },
        );
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!("{} · {} · {}", p.number(), p.label(), description));
    }
    painter.text(
        rect.center_bottom() - Vec2::new(0., 16.),
        egui::Align2::CENTER_CENTER,
        "Left and right are from your seated perspective",
        FontId::proportional(11.),
        text,
    );
}

pub fn elevation(ui: &mut egui::Ui, selected: Placement, height: f32, depth: f32) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 260.), egui::Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 10., ui.visuals().extreme_bg_color);
    let text = secondary(ui);
    p.text(
        rect.center_top() + Vec2::new(0., 17.),
        egui::Align2::CENTER_CENTER,
        "Side view  ·  Microphone height",
        FontId::proportional(11.),
        text,
    );
    let centre = rect.center();
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    let sofa = Rect::from_min_max(centre + Vec2::new(-20., 36.), centre + Vec2::new(90., 102.));
    p.rect(sofa, 10., ui.visuals().faint_bg_color, stroke);
    p.rect(
        Rect::from_min_max(centre + Vec2::new(68., -8.), centre + Vec2::new(92., 80.)),
        8.,
        ui.visuals().faint_bg_color,
        stroke,
    );
    p.line_segment(
        [
            Pos2::new(rect.left() + 12., centre.y),
            Pos2::new(rect.right() - 12., centre.y),
        ],
        Stroke::new(1_f32, BLUE.gamma_multiply(0.4)),
    );
    p.text(
        centre + Vec2::new(0., -23.),
        egui::Align2::CENTER_CENTER,
        "Seated ear level · point 1",
        FontId::proportional(11.),
        text,
    );
    for y in [-58., 58.] {
        for x in [-72., 72.] {
            p.circle(
                centre + Vec2::new(x, y),
                7.,
                ui.visuals().window_fill,
                Stroke::new(1.5_f32, BLUE),
            );
        }
    }
    p.text(
        centre + Vec2::new(0., -80.),
        egui::Align2::CENTER_CENTER,
        format!("High · {height:.0} cm above ears"),
        FontId::proportional(11.),
        text,
    );
    p.text(
        centre + Vec2::new(0., 82.),
        egui::Align2::CENTER_CENTER,
        format!("Low · {height:.0} cm below ears"),
        FontId::proportional(11.),
        text,
    );
    let [_, y, z] = selected.axes();
    let mic = centre + Vec2::new(y * 72., -z * 58.);
    p.line_segment(
        [mic + Vec2::new(0., 12.), mic + Vec2::new(0., 34.)],
        Stroke::new(2_f32, BLUE),
    );
    p.circle(mic, 11., BLUE, Stroke::NONE);
    p.text(
        mic,
        egui::Align2::CENTER_CENTER,
        selected.number().to_string(),
        FontId::proportional(11.),
        Color32::WHITE,
    );
    p.text(
        rect.center_bottom() - Vec2::new(0., 16.),
        egui::Align2::CENTER_CENTER,
        format!("Front / back · {depth:.0} cm from point 1"),
        FontId::proportional(11.),
        text,
    );
}
