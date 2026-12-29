use gpui::{App, Div, FontWeight, SharedString, div, prelude::*, px, rgb};
use gpui_component::{Theme, ThemeMode, h_flex, v_flex};

use std::{
    cell::Cell,
    fs,
    io::{self, Write},
    path::Path,
};

pub struct Palette {
    pub dark: bool,
    pub canvas: u32,
    pub panel: u32,
    pub alternate: u32,
    pub line: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub on_accent: u32,
    pub tint: u32,
    pub danger: u32,
    pub danger_bg: u32,
    pub warning: u32,
    pub warning_bg: u32,
    pub success: u32,
    pub hover: u32,
    pub overlay: u32,
    pub input: u32,
    pressed: u32,
    primary_hover: u32,
    primary_active: u32,
}

const LIGHT: Palette = Palette {
    dark: false,
    canvas: 0xf3f6fb,
    panel: 0xffffff,
    alternate: 0xf8faff,
    line: 0xdce4ef,
    text: 0x18263b,
    muted: 0x536680,
    accent: 0x205ac7,
    on_accent: 0xffffff,
    tint: 0xe2edff,
    danger: 0xb42742,
    danger_bg: 0xffedf0,
    warning: 0x915208,
    warning_bg: 0xfff5df,
    success: 0x097654,
    hover: 0xeaf0f9,
    overlay: 0x10234466,
    input: 0x92a4be,
    pressed: 0xd6e1f2,
    primary_hover: 0x184eb7,
    primary_active: 0x153f96,
};

const DARK: Palette = Palette {
    dark: true,
    canvas: 0x101722,
    panel: 0x192334,
    alternate: 0x151e2d,
    line: 0x2d3c52,
    text: 0xeaf1fc,
    muted: 0xa2b3cb,
    accent: 0x91baff,
    on_accent: 0x0c2347,
    tint: 0x233e68,
    danger: 0xff98a5,
    danger_bg: 0x402633,
    warning: 0xffca80,
    warning_bg: 0x392e20,
    success: 0x71dfb5,
    hover: 0x25344b,
    overlay: 0x060c17bf,
    input: 0x617795,
    pressed: 0x384b68,
    primary_hover: 0xaaccff,
    primary_active: 0x73a5f5,
};

// 管理窗口和快捷面板在独立进程中各自绘制，面板不启动 GPUI。
thread_local! {
    static ACTIVE: Cell<&'static Palette> = const { Cell::new(&LIGHT) };
}

pub fn colors() -> &'static Palette {
    ACTIVE.get()
}

const PREFERENCE: &str = "ui-theme";

pub fn load(root: &Path) -> io::Result<()> {
    let palette = match fs::read_to_string(root.join(PREFERENCE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => &LIGHT,
        Err(e) => return Err(e),
        Ok(name) => match name.trim() {
            "light" => &LIGHT,
            "dark" => &DARK,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "无效的界面主题")),
        },
    };
    ACTIVE.set(palette);
    Ok(())
}

pub fn toggle(root: &Path, cx: &mut App) -> io::Result<()> {
    let (name, next) = if colors().dark {
        ("light", &LIGHT)
    } else {
        ("dark", &DARK)
    };
    // 面板可能正好在另一个进程中启动，不能读到截断的偏好文件。
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    file.write_all(name.as_bytes())?;
    file.persist(root.join(PREFERENCE))?;
    ACTIVE.set(next);
    install(cx);
    Ok(())
}

pub fn install(cx: &mut App) {
    let c = colors();
    Theme::change(
        if c.dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    let theme = Theme::global_mut(cx);
    #[cfg(windows)]
    {
        theme.font_family = "Microsoft YaHei UI".into();
    }
    theme.font_size = px(16.);
    theme.radius = px(6.);
    theme.background = rgb(c.canvas).into();
    theme.foreground = rgb(c.text).into();
    theme.border = rgb(c.line).into();
    theme.input = rgb(c.input).into();
    theme.overlay = gpui::rgba(c.overlay).into();
    theme.muted = rgb(c.hover).into();
    theme.muted_foreground = rgb(c.muted).into();
    theme.primary = rgb(c.accent).into();
    theme.primary_hover = rgb(c.primary_hover).into();
    theme.primary_active = rgb(c.primary_active).into();
    theme.primary_foreground = rgb(c.on_accent).into();
    theme.ring = rgb(c.accent).into();
    theme.secondary = rgb(c.hover).into();
    theme.secondary_foreground = rgb(c.text).into();
    theme.secondary_hover = rgb(c.line).into();
    theme.secondary_active = rgb(c.pressed).into();
    theme.accent = rgb(c.tint).into();
    theme.accent_foreground = rgb(c.accent).into();
}

pub fn card() -> Div {
    v_flex()
        .w_full()
        .gap_3()
        .p_4()
        .rounded_lg()
        .border_1()
        .border_color(rgb(colors().line))
        .bg(rgb(colors().panel))
}
pub fn muted(s: impl Into<SharedString>) -> Div {
    div()
        .text_size(px(13.))
        .text_color(rgb(colors().muted))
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
