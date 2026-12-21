use eframe::egui;
use syncclipboard::client::desktop::Feedback;

pub(super) const CANVAS: egui::Color32 = egui::Color32::from_rgb(11, 18, 32);
pub(super) const PANEL: egui::Color32 = egui::Color32::from_rgb(16, 24, 36);
const SURFACE: egui::Color32 = egui::Color32::from_rgb(20, 31, 45);
const HOVER: egui::Color32 = egui::Color32::from_rgb(26, 37, 55);
const LINE: egui::Color32 = egui::Color32::from_rgb(37, 50, 68);
pub(super) const TEXT: egui::Color32 = egui::Color32::from_rgb(221, 235, 255);
pub(super) const MUTED: egui::Color32 = egui::Color32::from_rgb(143, 166, 191);
const CONTROL_LINE: egui::Color32 = egui::Color32::from_rgb(76, 98, 126);
const PRIMARY: egui::Color32 = egui::Color32::from_rgb(105, 167, 255);
pub(super) const SUCCESS: egui::Color32 = egui::Color32::from_rgb(16, 185, 129);
pub(super) const WARNING: egui::Color32 = egui::Color32::from_rgb(245, 158, 11);
pub(super) const DANGER: egui::Color32 = egui::Color32::from_rgb(248, 113, 113);

pub(super) fn install_theme(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.global_style_mut(|style| {
        use egui::{FontFamily, FontId, Stroke, TextStyle};
        style.text_styles = [
            (
                TextStyle::Small,
                FontId::new(12.0, FontFamily::Proportional),
            ),
            (TextStyle::Body, FontId::new(13.0, FontFamily::Proportional)),
            (
                TextStyle::Button,
                FontId::new(13.0, FontFamily::Proportional),
            ),
            (
                TextStyle::Monospace,
                FontId::new(12.0, FontFamily::Monospace),
            ),
            (
                TextStyle::Heading,
                FontId::new(20.0, FontFamily::Proportional),
            ),
        ]
        .into();
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style.spacing.interact_size = egui::vec2(28.0, 32.0);
        style.spacing.scroll = egui::style::ScrollStyle::solid();
        style.animation_time = 0.12;
        // 普通文案不参与划词，只有需要复制的内容显式开启选择。
        style.interaction.selectable_labels = false;
        let v = &mut style.visuals;
        v.override_text_color = Some(TEXT);
        v.panel_fill = CANVAS;
        v.window_fill = PANEL;
        v.window_corner_radius = 12.into();
        v.extreme_bg_color = CANVAS;
        v.faint_bg_color = SURFACE;
        v.selection.bg_fill = egui::Color32::from_rgb(30, 56, 88);
        v.selection.stroke = Stroke::new(2.0, PRIMARY);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
        for (widget, fill, stroke) in [
            (
                &mut v.widgets.inactive,
                SURFACE,
                Stroke::new(1.0, CONTROL_LINE),
            ),
            (&mut v.widgets.hovered, HOVER, Stroke::new(1.0, MUTED)),
            (&mut v.widgets.active, HOVER, Stroke::new(2.0, PRIMARY)),
            (&mut v.widgets.open, SURFACE, Stroke::new(1.0, PRIMARY)),
        ] {
            widget.bg_fill = fill;
            widget.weak_bg_fill = fill;
            widget.bg_stroke = stroke;
            widget.fg_stroke = Stroke::new(1.0, TEXT);
            widget.corner_radius = 7.into();
            widget.expansion = 0.0;
        }
    });
}

pub(super) fn section() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(egui::Stroke::new(1.0, LINE))
        .inner_margin(16)
        .corner_radius(10)
}

pub(super) fn primary(label: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(label).color(CANVAS).strong())
        .fill(PRIMARY)
        .stroke(egui::Stroke::NONE)
}
pub(super) fn subheading(ui: &mut egui::Ui, title: &str) {
    ui.label(egui::RichText::new(title).heading().size(15.0).strong());
}

pub(super) fn quiet_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(label).frame_when_inactive(false)
}

pub(super) fn nav_button(label: &str, selected: bool) -> egui::Button<'_> {
    let text = if selected {
        egui::RichText::new(label).color(PRIMARY).strong()
    } else {
        egui::RichText::new(label).color(MUTED)
    };
    egui::Button::selectable(selected, text).frame_when_inactive(selected)
}

pub(super) fn table_header() -> egui::Frame {
    egui::Frame::new()
        .fill(SURFACE)
        .inner_margin(egui::Margin::symmetric(12, 4))
}

pub(super) fn table_cell(ui: &mut egui::Ui, width: f32, text: egui::RichText) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, 28.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_size(egui::vec2(width, 28.0));
            ui.add(egui::Label::new(text).truncate());
        },
    );
}

pub(super) fn field_label(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.label(egui::RichText::new(label).color(MUTED))
}

pub(super) fn form_text(
    ui: &mut egui::Ui,
    label: &str,
    value: &mut String,
    password: bool,
) -> egui::Response {
    let label = field_label(ui, label);
    text_field(ui, value, password).labelled_by(label.id)
}

pub(super) fn text_field(ui: &mut egui::Ui, value: &mut String, password: bool) -> egui::Response {
    ui.add_sized(
        [ui.available_width(), 32.0],
        egui::TextEdit::singleline(value).password(password),
    )
}

pub(super) fn show_feedback(ui: &mut egui::Ui, feedback: &Feedback) {
    let color = if feedback.error { DANGER } else { SUCCESS };
    ui.add(
        egui::Label::new(egui::RichText::new(&feedback.text).color(color))
            .selectable(feedback.error),
    );
}

pub(super) fn confirmation(
    ctx: &egui::Context,
    title: &str,
    consequence: &str,
    action: &str,
) -> Option<bool> {
    let modal_id = egui::Id::unique(title);
    let focus_id = egui::Id::unique((title, "initial_focus"));
    let modal = egui::Modal::new(modal_id).show(ctx, |ui| {
        ui.set_width(360.0);
        ui.heading(title);
        ui.label(consequence);
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let cancel = ui.button("取消");
            let first_frame =
                ui.data_mut(|data| !*data.get_temp_mut_or_insert_with(focus_id, || false));
            if first_frame {
                cancel.request_focus();
                ui.data_mut(|data| data.insert_temp(focus_id, true));
            }
            if cancel.clicked() {
                Some(false)
            } else if ui
                .add(
                    egui::Button::new(egui::RichText::new(action).color(CANVAS).strong())
                        .fill(DANGER),
                )
                .clicked()
            {
                Some(true)
            } else {
                None
            }
        })
        .inner
    });
    let result = modal
        .inner
        .or_else(|| modal.should_close().then_some(false));
    if result.is_some() {
        ctx.data_mut(|data| data.remove::<bool>(focus_id));
    }
    result
}

pub(super) fn install_fonts(ctx: &egui::Context) {
    // 优先使用系统 TTF；TTC 在部分字体后端不可靠，因此不作为首选。
    let candidates = if cfg!(windows) {
        vec![
            r"C:\Windows\Fonts\Deng.ttf",
            r"C:\Windows\Fonts\simhei.ttf",
            r"C:\Windows\Fonts\simsunb.ttf",
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            "/System/Library/Fonts/Hiragino Sans GB.ttc",
            "/System/Library/Fonts/STHeiti Light.ttc",
        ]
    } else {
        vec![
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        ]
    };
    let Some(bytes) = candidates.iter().find_map(|path| std::fs::read(path).ok()) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk".to_string(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.push("cjk".to_string());
        }
    }
    ctx.set_fonts(fonts);
}
