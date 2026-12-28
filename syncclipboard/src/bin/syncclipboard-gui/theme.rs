use gpui::{App, Div, FontWeight, SharedString, div, prelude::*, px, rgb};
use gpui_component::{Theme, ThemeMode, h_flex, v_flex};

pub const CANVAS: u32 = 0x101419;
pub const PANEL: u32 = 0x191f27;
pub const LINE: u32 = 0x2a333e;
pub const TEXT: u32 = 0xf1f5fa;
pub const MUTED: u32 = 0xa0aebe;
pub const ACCENT: u32 = 0x55dfc1;
pub const TINT: u32 = 0x183934;
pub const DANGER: u32 = 0xff908e;
pub const WARNING: u32 = 0xf2bd72;

pub fn install(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    let theme = Theme::global_mut(cx);
    #[cfg(windows)]
    {
        theme.font_family = "Microsoft YaHei UI".into();
    }
    theme.font_size = px(16.);
    theme.radius = px(6.);
    theme.background = rgb(CANVAS).into();
    theme.foreground = rgb(TEXT).into();
    theme.border = rgb(0x65768a).into();
    theme.input = rgb(0x65768a).into();
    theme.overlay = gpui::rgba(0x05080eb8).into();
    theme.muted = rgb(0x242d38).into();
    theme.muted_foreground = rgb(MUTED).into();
    theme.primary = rgb(ACCENT).into();
    theme.primary_hover = rgb(0x78ecd3).into();
    theme.primary_active = rgb(0x3bc3a6).into();
    theme.primary_foreground = rgb(0x092c28).into();
    theme.ring = rgb(ACCENT).into();
    theme.secondary = rgb(0x27313d).into();
    theme.secondary_hover = rgb(0x35404e).into();
    theme.secondary_active = rgb(0x404c5c).into();
    theme.accent = rgb(TINT).into();
    theme.accent_foreground = rgb(ACCENT).into();
}

pub fn card() -> Div {
    v_flex()
        .w_full()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(rgb(LINE))
        .bg(rgb(PANEL))
}
pub fn muted(s: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .text_color(rgb(MUTED))
        .child(s.into())
}
pub fn heading(s: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(s.into())
}
pub fn badge(label: &'static str, color: u32) -> Div {
    h_flex()
        .gap_2()
        .child(div().size(px(7.)).rounded_full().bg(rgb(color)))
        .child(div().text_sm().text_color(rgb(color)).child(label))
}
