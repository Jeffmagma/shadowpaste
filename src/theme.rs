//! Colors and widget styles.

use iced::border::{self, Border};
use iced::widget::{button, container, scrollable, text_input};
use iced::{color, Color, Font, Shadow, Theme, Vector};

pub const BACKGROUND: Color = color!(0x020617);
pub const SURFACE: Color = color!(0x0f172a);
pub const RAISED: Color = color!(0x1e293b);
pub const BORDER: Color = color!(0x334155);
pub const TEXT: Color = color!(0xe2e8f0);
pub const MUTED: Color = color!(0x94a3b8);
pub const FAINT: Color = color!(0x64748b);
pub const ACCENT: Color = color!(0x60a5fa);
pub const DANGER: Color = color!(0xf87171);
pub const MATCH: Color = color!(0xfef08a);

pub const UI: Font = Font::with_name("Segoe UI");
pub const BOLD: Font = Font { weight: iced::font::Weight::Semibold, ..UI };
pub const MONO: Font = Font::with_name("Consolas");
/// width of a Consolas character, relative to the font size
pub const MONO_ADVANCE: f32 = 0.55;

/// symbols from the icon font that comes with Windows
pub const ICONS: Font = Font::with_name("Segoe MDL2 Assets");
pub const ICON_CLOSE: &str = "\u{E8BB}";
pub const ICON_MINIMIZE: &str = "\u{E921}";
pub const ICON_MAXIMIZE: &str = "\u{E922}";
pub const ICON_RESTORE: &str = "\u{E923}";
pub const ICON_SEARCH: char = '\u{E721}';

pub fn theme() -> Theme {
	Theme::custom(
		"shadowpaste",
		iced::theme::Palette {
			background: BACKGROUND,
			text: TEXT,
			primary: ACCENT,
			success: color!(0x4ade80),
			warning: color!(0xfacc15),
			danger: DANGER,
		},
	)
}

fn filled(color: Color, border: Border) -> container::Style {
	container::Style { background: Some(color.into()), border, ..Default::default() }
}

pub fn window(_: &Theme) -> container::Style {
	filled(BACKGROUND, border::color(RAISED).width(1))
}

pub fn titlebar(_: &Theme) -> container::Style {
	filled(SURFACE, Border::default())
}

pub fn card(hovered: bool) -> impl Fn(&Theme) -> container::Style {
	move |_| match hovered {
		true => filled(RAISED, border::rounded(8).color(BORDER).width(1)),
		false => filled(SURFACE, border::rounded(8).color(RAISED).width(1)),
	}
}

pub fn row(selected: bool) -> impl Fn(&Theme) -> container::Style {
	move |_| match selected {
		true => filled(RAISED, border::rounded(6).color(ACCENT.scale_alpha(0.5)).width(1)),
		false => container::Style::default(),
	}
}

pub fn floating(_: &Theme) -> container::Style {
	container::Style {
		shadow: Shadow { color: Color::BLACK.scale_alpha(0.5), offset: Vector::new(0.0, 6.0), blur_radius: 18.0 },
		..filled(SURFACE, border::rounded(8).color(BORDER).width(1))
	}
}

pub fn dimmed(_: &Theme) -> container::Style {
	filled(Color::BLACK.scale_alpha(0.6), Border::default())
}

pub fn problem(_: &Theme) -> container::Style {
	filled(DANGER.scale_alpha(0.12), border::rounded(6).color(DANGER.scale_alpha(0.4)).width(1))
}

fn flat(background: Option<Color>, text_color: Color, radius: f32) -> button::Style {
	button::Style { background: background.map(Into::into), text_color, border: border::rounded(radius), ..Default::default() }
}

fn hot(status: button::Status) -> bool {
	matches!(status, button::Status::Hovered | button::Status::Pressed)
}

pub fn caption_button(danger: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
	move |_, status| match (hot(status), danger) {
		(false, _) => flat(None, MUTED, 0.0),
		(true, false) => flat(Some(RAISED), TEXT, 0.0),
		(true, true) => flat(Some(color!(0xef4444)), Color::WHITE, 0.0),
	}
}

pub fn menu_item(text: Color) -> impl Fn(&Theme, button::Status) -> button::Style {
	move |_, status| flat(hot(status).then_some(RAISED), text, 4.0)
}

pub fn delete_icon(_: &Theme, status: button::Status) -> button::Style {
	flat(hot(status).then_some(BORDER), if hot(status) { DANGER } else { MUTED }, 6.0)
}

pub fn plain_button(_: &Theme, status: button::Status) -> button::Style {
	flat(Some(if hot(status) { BORDER } else { RAISED }), TEXT, 6.0)
}

pub fn danger_button(_: &Theme, status: button::Status) -> button::Style {
	flat(Some(if hot(status) { color!(0xef4444) } else { color!(0xb91c1c) }), Color::WHITE, 6.0)
}

pub fn search(_: &Theme, status: text_input::Status) -> text_input::Style {
	let focused = matches!(status, text_input::Status::Focused { .. });
	text_input::Style {
		background: SURFACE.into(),
		border: border::rounded(8).color(if focused { ACCENT.scale_alpha(0.6) } else { RAISED }).width(1),
		icon: if focused { ACCENT } else { FAINT },
		placeholder: FAINT,
		value: TEXT,
		selection: ACCENT.scale_alpha(0.35),
	}
}

pub fn scrollbar(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
	let active = matches!(status, scrollable::Status::Hovered { .. } | scrollable::Status::Dragged { .. });
	let rail = scrollable::Rail {
		background: None,
		border: Border::default(),
		scroller: scrollable::Scroller {
			background: (if active { FAINT } else { BORDER }).into(),
			border: border::rounded(4),
		},
	};
	scrollable::Style {
		container: container::Style::default(),
		vertical_rail: rail,
		horizontal_rail: rail,
		gap: None,
		..scrollable::default(theme, status)
	}
}
