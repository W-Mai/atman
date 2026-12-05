use std::sync::RwLock;
use std::{cell::Cell, marker::PhantomData, ops::Deref, rc::Rc};

use ratatui::style::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeMode {
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColor(Color);

impl ThemeColor {
    pub fn new(c: Color) -> Self {
        Self(c)
    }

    pub fn into_inner(self) -> Color {
        self.0
    }

    pub fn rgb(self) -> (u8, u8, u8) {
        match self.0 {
            Color::Rgb(r, g, b) => (r, g, b),
            Color::Cyan => (40, 180, 180),
            Color::DarkGray => (96, 96, 96),
            Color::Gray => (128, 128, 128),
            Color::Green => (70, 175, 70),
            Color::Yellow => (190, 175, 55),
            Color::Red => (190, 65, 65),
            Color::Blue => (0, 0, 200),
            Color::Magenta => (200, 0, 200),
            Color::LightCyan => (80, 200, 200),
            Color::LightBlue => (100, 149, 237),
            Color::LightGreen => (144, 238, 144),
            Color::LightRed => (255, 128, 128),
            Color::LightMagenta => (255, 128, 255),
            Color::LightYellow => (255, 230, 128),
            Color::White => (240, 240, 240),
            Color::Black => (16, 16, 16),
            _ => (128, 128, 128),
        }
    }

    pub fn lerp(self, other: impl Into<Color>, t: f64) -> Color {
        let (ar, ag, ab) = self.rgb();
        let other = other.into();
        let (br, bg, bb) = match other {
            Color::Rgb(r, g, b) => (r, g, b),
            Color::Cyan => (40, 180, 180),
            Color::DarkGray => (96, 96, 96),
            Color::Gray => (128, 128, 128),
            Color::Green => (70, 175, 70),
            Color::Yellow => (190, 175, 55),
            Color::Red => (190, 65, 65),
            Color::Blue => (0, 0, 200),
            Color::Magenta => (200, 0, 200),
            Color::LightCyan => (80, 200, 200),
            Color::LightBlue => (100, 149, 237),
            Color::LightGreen => (144, 238, 144),
            Color::LightRed => (255, 128, 128),
            Color::LightMagenta => (255, 128, 255),
            Color::LightYellow => (255, 230, 128),
            Color::White => (240, 240, 240),
            Color::Black => (16, 16, 16),
            _ => (128, 128, 128),
        };
        let t = t.clamp(0.0, 1.0);
        Color::Rgb(
            (ar as f64 + (br as f64 - ar as f64) * t).round() as u8,
            (ag as f64 + (bg as f64 - ag as f64) * t).round() as u8,
            (ab as f64 + (bb as f64 - ab as f64) * t).round() as u8,
        )
    }
}

impl From<Color> for ThemeColor {
    fn from(c: Color) -> Self {
        Self(c)
    }
}

impl From<ThemeColor> for Color {
    fn from(c: ThemeColor) -> Self {
        c.0
    }
}

impl Deref for ThemeColor {
    type Target = Color;
    fn deref(&self) -> &Color {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    pub mode: ThemeMode,
    pub code_bg: ThemeColor,
    pub work_bg: ThemeColor,
    pub workflow_done_fg: ThemeColor,
    pub work_detail_bg: ThemeColor,
    pub work_output_bg: ThemeColor,
    pub work_hover_bg: ThemeColor,
    pub queue_insert_fg: ThemeColor,
    pub queue_insert_bg: ThemeColor,
    pub work_title_fg: ThemeColor,
    pub work_action_fg: ThemeColor,
    pub work_meta_fg: ThemeColor,
    pub work_boundary_fg: ThemeColor,
    pub project_title_fg: ThemeColor,
    pub project_session_fg: ThemeColor,
    pub project_meta_fg: ThemeColor,
    pub project_completed_fg: ThemeColor,
    pub user_msg_bg: ThemeColor,
    pub note_info_bg: ThemeColor,
    pub note_warn_bg: ThemeColor,
    pub note_error_bg: ThemeColor,
    pub note_success_bg: ThemeColor,
    pub note_debug_bg: ThemeColor,
    pub diff_add_fg: ThemeColor,
    pub diff_add_bg: ThemeColor,
    pub diff_remove_fg: ThemeColor,
    pub diff_remove_bg: ThemeColor,
    pub tinted_fg: ThemeColor,
    pub subtle_fg: ThemeColor,
    pub modal_bg: ThemeColor,
    pub panel_bg: ThemeColor,
    pub accent: ThemeColor,
    pub reasoning_peak: [ThemeColor; 8],
    pub success: ThemeColor,
    pub warn: ThemeColor,
    pub error: ThemeColor,
    pub highlight_bg: ThemeColor,
    pub border: ThemeColor,
    pub heading: ThemeColor,
    pub meta_fg: ThemeColor,
    pub shadow: ThemeColor,
}

impl Theme {
    #[cfg(test)]
    pub(crate) fn test_modes() -> [Self; 2] {
        [Self::dark(), Self::light()]
    }

    /// Run synchronous rendering with this immutable theme snapshot. Nested reads share the snapshot; return and unwind restore the previous scope.
    pub fn with<T>(self, render: impl FnOnce() -> T) -> T {
        let _scope = ThemeScope {
            previous: RENDER_THEME.with(|current| current.replace(Some(self))),
            _local: PhantomData,
        };
        render()
    }

    pub(crate) fn permission_color(self, color: atman_runtime::trust::ModeColor) -> Color {
        use atman_runtime::trust::ModeColor;
        match color {
            ModeColor::Cyan => self.accent.into(),
            ModeColor::Green => self.success.into(),
            ModeColor::Yellow => self.warn.into(),
            ModeColor::Orange => self.warn.lerp(self.error, 0.35),
            ModeColor::Red => self.error.into(),
        }
    }

    fn dark() -> Self {
        Self {
            mode: ThemeMode::Dark,
            code_bg: ThemeColor(Color::Rgb(22, 24, 28)),
            work_bg: ThemeColor(Color::Rgb(16, 19, 24)),
            workflow_done_fg: ThemeColor(Color::Rgb(130, 155, 142)),
            work_detail_bg: ThemeColor(Color::Rgb(23, 26, 32)),
            work_output_bg: ThemeColor(Color::Rgb(20, 23, 28)),
            work_hover_bg: ThemeColor(Color::Rgb(34, 39, 48)),
            queue_insert_fg: ThemeColor(Color::Rgb(131, 185, 206)),
            queue_insert_bg: ThemeColor(Color::Rgb(28, 35, 40)),
            work_title_fg: ThemeColor(Color::Rgb(138, 144, 154)),
            work_action_fg: ThemeColor(Color::Rgb(212, 216, 224)),
            work_meta_fg: ThemeColor(Color::Rgb(106, 112, 122)),
            work_boundary_fg: ThemeColor(Color::Rgb(58, 64, 74)),
            project_title_fg: ThemeColor(Color::Rgb(212, 212, 212)),
            project_session_fg: ThemeColor(Color::Rgb(144, 144, 144)),
            project_meta_fg: ThemeColor(Color::Rgb(110, 110, 110)),
            project_completed_fg: ThemeColor(Color::Rgb(207, 139, 255)),
            user_msg_bg: ThemeColor(Color::Rgb(38, 42, 54)),
            note_info_bg: ThemeColor(Color::Rgb(20, 26, 34)),
            note_warn_bg: ThemeColor(Color::Rgb(38, 30, 16)),
            note_error_bg: ThemeColor(Color::Rgb(40, 20, 22)),
            note_success_bg: ThemeColor(Color::Rgb(18, 32, 22)),
            note_debug_bg: ThemeColor(Color::Rgb(22, 22, 24)),
            diff_add_fg: ThemeColor(Color::Rgb(126, 150, 134)),
            diff_add_bg: ThemeColor(Color::Rgb(26, 33, 30)),
            diff_remove_fg: ThemeColor(Color::Rgb(160, 128, 132)),
            diff_remove_bg: ThemeColor(Color::Rgb(35, 28, 30)),
            tinted_fg: ThemeColor(Color::Gray),
            subtle_fg: ThemeColor(Color::Rgb(96, 96, 96)),
            modal_bg: ThemeColor(Color::Rgb(12, 14, 18)),
            panel_bg: ThemeColor(Color::Rgb(28, 30, 36)),
            accent: ThemeColor(Color::Cyan),
            reasoning_peak: [
                ThemeColor(Color::Rgb(255, 104, 132)),
                ThemeColor(Color::Rgb(255, 160, 92)),
                ThemeColor(Color::Rgb(246, 210, 96)),
                ThemeColor(Color::Rgb(172, 222, 101)),
                ThemeColor(Color::Rgb(90, 215, 174)),
                ThemeColor(Color::Rgb(83, 203, 230)),
                ThemeColor(Color::Rgb(129, 163, 255)),
                ThemeColor(Color::Rgb(202, 139, 255)),
            ],
            success: ThemeColor(Color::Green),
            warn: ThemeColor(Color::Yellow),
            error: ThemeColor(Color::Red),
            highlight_bg: ThemeColor(Color::DarkGray),
            border: ThemeColor(Color::DarkGray),
            heading: ThemeColor(Color::Cyan),
            meta_fg: ThemeColor(Color::DarkGray),
            shadow: ThemeColor(Color::Rgb(0, 0, 0)),
        }
    }

    fn light() -> Self {
        Self {
            mode: ThemeMode::Light,
            code_bg: ThemeColor(Color::Rgb(240, 240, 240)),
            work_bg: ThemeColor(Color::Rgb(241, 243, 245)),
            workflow_done_fg: ThemeColor(Color::Rgb(84, 114, 97)),
            work_detail_bg: ThemeColor(Color::Rgb(225, 227, 231)),
            work_output_bg: ThemeColor(Color::Rgb(240, 241, 242)),
            work_hover_bg: ThemeColor(Color::Rgb(217, 226, 231)),
            queue_insert_fg: ThemeColor(Color::Rgb(37, 106, 136)),
            queue_insert_bg: ThemeColor(Color::Rgb(202, 211, 218)),
            work_title_fg: ThemeColor(Color::Rgb(78, 84, 94)),
            work_action_fg: ThemeColor(Color::Rgb(28, 30, 34)),
            work_meta_fg: ThemeColor(Color::Rgb(112, 118, 128)),
            work_boundary_fg: ThemeColor(Color::Rgb(174, 180, 190)),
            project_title_fg: ThemeColor(Color::Rgb(32, 32, 32)),
            project_session_fg: ThemeColor(Color::Rgb(96, 96, 96)),
            project_meta_fg: ThemeColor(Color::Rgb(116, 116, 116)),
            project_completed_fg: ThemeColor(Color::Rgb(143, 56, 185)),
            user_msg_bg: ThemeColor(Color::Rgb(220, 225, 235)),
            note_info_bg: ThemeColor(Color::Rgb(220, 232, 244)),
            note_warn_bg: ThemeColor(Color::Rgb(248, 236, 210)),
            note_error_bg: ThemeColor(Color::Rgb(250, 220, 220)),
            note_success_bg: ThemeColor(Color::Rgb(210, 240, 210)),
            note_debug_bg: ThemeColor(Color::Rgb(235, 235, 240)),
            diff_add_fg: ThemeColor(Color::Rgb(78, 103, 86)),
            diff_add_bg: ThemeColor(Color::Rgb(225, 231, 227)),
            diff_remove_fg: ThemeColor(Color::Rgb(120, 88, 92)),
            diff_remove_bg: ThemeColor(Color::Rgb(233, 225, 227)),
            tinted_fg: ThemeColor(Color::Rgb(30, 30, 30)),
            subtle_fg: ThemeColor(Color::Rgb(96, 96, 96)),
            modal_bg: ThemeColor(Color::Rgb(250, 250, 250)),
            panel_bg: ThemeColor(Color::Rgb(232, 232, 236)),
            accent: ThemeColor(Color::Rgb(0, 120, 160)),
            reasoning_peak: [
                ThemeColor(Color::Rgb(191, 52, 83)),
                ThemeColor(Color::Rgb(183, 86, 29)),
                ThemeColor(Color::Rgb(151, 115, 12)),
                ThemeColor(Color::Rgb(92, 132, 26)),
                ThemeColor(Color::Rgb(24, 135, 95)),
                ThemeColor(Color::Rgb(21, 128, 157)),
                ThemeColor(Color::Rgb(66, 103, 200)),
                ThemeColor(Color::Rgb(135, 68, 194)),
            ],
            success: ThemeColor(Color::Rgb(0, 128, 0)),
            warn: ThemeColor(Color::Rgb(140, 95, 0)),
            error: ThemeColor(Color::Rgb(180, 0, 0)),
            highlight_bg: ThemeColor(Color::Rgb(200, 220, 240)),
            border: ThemeColor(Color::Rgb(180, 180, 180)),
            heading: ThemeColor(Color::Rgb(0, 100, 140)),
            meta_fg: ThemeColor(Color::Rgb(140, 140, 140)),
            shadow: ThemeColor(Color::Rgb(180, 180, 180)),
        }
    }
}

static THEME: RwLock<Option<Theme>> = RwLock::new(None);

thread_local! {
    static RENDER_THEME: Cell<Option<Theme>> = const { Cell::new(None) };
}

struct ThemeScope {
    previous: Option<Theme>,
    _local: PhantomData<Rc<()>>,
}

impl Drop for ThemeScope {
    fn drop(&mut self) {
        RENDER_THEME.with(|current| current.set(self.previous));
    }
}

pub fn theme() -> Theme {
    if let Some(snapshot) = RENDER_THEME.with(Cell::get) {
        return snapshot;
    }
    if let Some(t) = *THEME.read().unwrap() {
        return t;
    }
    let t = build_theme(detect_mode());
    *THEME.write().unwrap() = Some(t);
    t
}

pub fn current_mode() -> ThemeMode {
    theme().mode
}

pub fn set_mode(mode: ThemeMode) -> bool {
    let mut slot = THEME.write().unwrap();
    let changed = slot.map(|t| t.mode) != Some(mode);
    *slot = Some(build_theme(mode));
    changed
}

fn build_theme(mode: ThemeMode) -> Theme {
    match mode {
        ThemeMode::Light => Theme::light(),
        ThemeMode::Dark => Theme::dark(),
    }
}

pub fn detect_mode() -> ThemeMode {
    if let Ok(v) = std::env::var("ATMAN_THEME") {
        match v.to_ascii_lowercase().as_str() {
            "light" => return ThemeMode::Light,
            "dark" => return ThemeMode::Dark,
            _ => {}
        }
    }
    let preference =
        atman_runtime::config_hub::ConfigHub::global().and_then(|hub| hub.theme_preference());
    if let Some(mode) = mode_from_preference(preference) {
        return mode;
    }
    let mut opts = terminal_colorsaurus::QueryOptions::default();
    opts.timeout = std::time::Duration::from_millis(80);
    match terminal_colorsaurus::theme_mode(opts) {
        Ok(terminal_colorsaurus::ThemeMode::Light) => ThemeMode::Light,
        Ok(terminal_colorsaurus::ThemeMode::Dark) => ThemeMode::Dark,
        _ => ThemeMode::Dark,
    }
}

fn mode_from_preference(
    preference: Result<
        atman_runtime::config_hub::ThemePreference,
        atman_runtime::config_hub::ConfigError,
    >,
) -> Option<ThemeMode> {
    use atman_runtime::config_hub::ThemePreference;

    match preference {
        Ok(ThemePreference::Light) => Some(ThemeMode::Light),
        Ok(ThemePreference::Dark) => Some(ThemeMode::Dark),
        Ok(ThemePreference::Auto) | Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_theme_is_nested_unwind_safe_and_independent_of_the_global_lock() {
        let dark = Theme::dark();
        let light = Theme::light();
        assert_eq!(RENDER_THEME.with(Cell::get), None);
        dark.with(|| {
            assert_eq!(theme(), dark);
            let failed = std::panic::catch_unwind(|| {
                light.with(|| {
                    assert_eq!(theme(), light);
                    panic!("render failed");
                });
            });
            assert!(failed.is_err());
            assert_eq!(theme(), dark);
            std::thread::spawn(move || {
                assert_eq!(RENDER_THEME.with(Cell::get), None);
                light.with(|| assert_eq!(theme(), light));
                assert_eq!(RENDER_THEME.with(Cell::get), None);
            })
            .join()
            .unwrap();
        });
        assert_eq!(RENDER_THEME.with(Cell::get), None);

        let (locked, ready) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let _guard = THEME.write().unwrap();
            locked.send(()).unwrap();
            wait.recv().unwrap();
        });
        ready.recv().unwrap();
        let (rendered, result) = std::sync::mpsc::channel();
        let renderer = std::thread::spawn(move || dark.with(|| rendered.send(theme()).unwrap()));
        let actual = result.recv_timeout(std::time::Duration::from_secs(2));
        release.send(()).unwrap();
        writer.join().unwrap();
        renderer.join().unwrap();
        assert_eq!(actual.unwrap(), dark);
    }

    #[test]
    fn theme_preference_maps_explicit_modes_and_falls_back() {
        use atman_runtime::config_hub::{ConfigError, ThemePreference};

        assert_eq!(
            mode_from_preference(Ok(ThemePreference::Light)),
            Some(ThemeMode::Light)
        );
        assert_eq!(
            mode_from_preference(Ok(ThemePreference::Dark)),
            Some(ThemeMode::Dark)
        );
        assert_eq!(mode_from_preference(Ok(ThemePreference::Auto)), None);
        assert_eq!(
            mode_from_preference(Err(ConfigError::Invalid("invalid theme".into()))),
            None
        );
    }

    #[test]
    fn lerp_at_zero_returns_a() {
        let a = ThemeColor(Color::Rgb(0, 0, 0));
        let b = ThemeColor(Color::Rgb(100, 100, 100));
        assert_eq!(a.lerp(b, 0.0), Color::Rgb(0, 0, 0));
    }

    #[test]
    fn lerp_at_one_returns_b() {
        let a = ThemeColor(Color::Rgb(0, 0, 0));
        let b = Color::Rgb(100, 100, 100);
        assert_eq!(a.lerp(b, 1.0), Color::Rgb(100, 100, 100));
    }

    #[test]
    fn lerp_at_half_is_midpoint() {
        let a = ThemeColor(Color::Rgb(0, 0, 0));
        let b = Color::Rgb(100, 100, 100);
        assert_eq!(a.lerp(b, 0.5), Color::Rgb(50, 50, 50));
    }

    #[test]
    fn lerp_clamps_t() {
        let a = ThemeColor(Color::Rgb(0, 0, 0));
        let b = Color::Rgb(100, 100, 100);
        assert_eq!(a.lerp(b, -1.0), Color::Rgb(0, 0, 0));
        assert_eq!(a.lerp(b, 2.0), Color::Rgb(100, 100, 100));
    }

    #[test]
    fn lerp_accepts_raw_color() {
        let a = ThemeColor(Color::Rgb(0, 0, 0));
        assert_eq!(a.lerp(Color::Rgb(100, 0, 0), 1.0), Color::Rgb(100, 0, 0));
    }

    #[test]
    fn deref_exposes_inner_color() {
        let c = ThemeColor(Color::Cyan);
        assert_eq!(*c, Color::Cyan);
    }

    #[test]
    fn into_color_roundtrip() {
        let original = Color::Rgb(42, 42, 42);
        let themed: ThemeColor = original.into();
        let back: Color = themed.into();
        assert_eq!(back, original);
    }

    #[test]
    fn rgb_handles_named_colors() {
        assert_eq!(ThemeColor(Color::Cyan).rgb(), (40, 180, 180));
        assert_eq!(ThemeColor(Color::White).rgb(), (240, 240, 240));
        assert_eq!(ThemeColor(Color::Black).rgb(), (16, 16, 16));
    }

    #[test]
    fn document_flow_layers_are_distinct_in_every_theme() {
        for theme in [Theme::dark(), Theme::light()] {
            assert_ne!(theme.work_bg, theme.work_detail_bg);
            assert_ne!(theme.work_bg, theme.workflow_done_fg);
            assert_ne!(theme.work_detail_bg, theme.work_output_bg);
            assert_ne!(theme.work_bg, theme.work_hover_bg);
            assert_ne!(theme.work_boundary_fg, theme.work_bg);
            assert_ne!(theme.queue_insert_fg, theme.tinted_fg);
            assert_ne!(theme.queue_insert_bg, theme.work_bg);
            assert_ne!(theme.queue_insert_fg, theme.queue_insert_bg);
        }
    }

    #[test]
    fn work_foreground_contrast_follows_action_title_meta_hierarchy() {
        let contrast = |foreground: ThemeColor, background: ThemeColor| {
            let luminance = |color: ThemeColor| {
                let (red, green, blue) = color.rgb();
                0.2126 * f64::from(red) + 0.7152 * f64::from(green) + 0.0722 * f64::from(blue)
            };
            (luminance(foreground) - luminance(background)).abs()
        };
        for theme in [Theme::dark(), Theme::light()] {
            let action = contrast(theme.work_action_fg, theme.work_bg);
            let title = contrast(theme.work_title_fg, theme.work_bg);
            let meta = contrast(theme.work_meta_fg, theme.work_bg);
            assert!(action > title, "actions must lead structural titles");
            assert!(title > meta, "structural titles must lead metadata");
            let project = contrast(theme.project_title_fg, theme.work_bg);
            let session = contrast(theme.project_session_fg, theme.work_bg);
            let metadata = contrast(theme.project_meta_fg, theme.work_bg);
            assert!(
                project > session && session > metadata,
                "project, session and metadata contrast must remain ordered"
            );
            for color in [
                theme.project_title_fg,
                theme.project_session_fg,
                theme.project_meta_fg,
            ] {
                let (red, green, blue) = color.rgb();
                assert_eq!(
                    (red, green),
                    (green, blue),
                    "project foregrounds must use neutral grays"
                );
            }
        }
    }

    #[test]
    fn warn_text_is_readable_on_the_card_backgrounds_of_the_light_theme() {
        // WCAG contrast ratio of two colours.
        let ratio = |a: ThemeColor, b: ThemeColor| {
            let channel = |v: u8| {
                let v = f64::from(v) / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            let luminance = |c: ThemeColor| {
                let (r, g, b) = c.rgb();
                0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
            };
            let (hi, lo) = (
                luminance(a).max(luminance(b)),
                luminance(a).min(luminance(b)),
            );
            (hi + 0.05) / (lo + 0.05)
        };
        let light = Theme::light();
        for background in [light.work_detail_bg, light.code_bg, light.work_output_bg] {
            assert!(ratio(light.warn, background) >= 4.0, "{background:?}");
        }
    }

    #[test]
    fn diff_palette_is_muted_and_distinct_in_every_theme() {
        for theme in [Theme::dark(), Theme::light()] {
            assert_ne!(theme.diff_add_bg, theme.code_bg);
            assert_ne!(theme.diff_remove_bg, theme.code_bg);
            assert_ne!(theme.diff_add_bg, theme.diff_remove_bg);
            for color in [theme.diff_add_fg, theme.diff_remove_fg] {
                let (red, green, blue) = color.rgb();
                let chroma = red.max(green).max(blue) - red.min(green).min(blue);
                assert!(chroma <= 32, "diff foreground must remain low-saturation");
            }
        }
    }
}
