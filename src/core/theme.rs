//! Color themes, loaded from `~/.config/dtop/themes/<name>.yaml`.
//!
//! Every key is optional. A missing key keeps the built-in color.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ratatui::style::Color;
use serde::{Deserialize, Deserializer};

/// The name of the built-in theme
const BUILT_IN: &str = "default";

/// Declares a group of colors with their built-in values
macro_rules! colors {
    ($(#[$meta:meta])* $name:ident { $($field:ident: $default:expr),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $name {
            $(#[serde(deserialize_with = "color")] pub $field: Color,)+
        }

        impl Default for $name {
            fn default() -> Self {
                Self { $($field: $default),+ }
            }
        }
    };
}

colors!(
    /// CPU and memory usage levels
    UsageColors {
        low: Color::Green,
        medium: Color::Yellow,
        high: Color::Red,
    }
);

colors!(
    /// Status icon of a container without a health check
    StateColors {
        running: Color::Green,
        paused: Color::Yellow,
        restarting: Color::Yellow,
        removing: Color::Yellow,
        exited: Color::Red,
        dead: Color::Red,
        created: Color::Cyan,
        unknown: Color::Gray,
    }
);

colors!(
    /// Status icon of a container with a health check
    HealthColors {
        healthy: Color::Green,
        unhealthy: Color::Red,
        starting: Color::Yellow,
    }
);

colors!(
    /// Toasts, host banners and error text
    StatusColors {
        success: Color::Green,
        warning: Color::Yellow,
        error: Color::Red,
    }
);

colors!(AccentColors {
    header: Color::Cyan,
    marked: Color::Magenta,
    search_bar: Color::Yellow,
});

colors!(
    /// Log view search matches
    SearchColors {
        match_fg: Color::Black,
        match_bg: Color::Yellow,
        current_fg: Color::Black,
        current_bg: Color::LightMagenta,
    }
);

colors!(
    /// Timestamps and formatted JSON in the log view
    LogColors {
        timestamp: Color::Yellow,
        timestamp_repeated: Color::DarkGray,
        json_key: Color::Cyan,
        json_punctuation: Color::Gray,
        json_string: Color::White,
        json_number: Color::Yellow,
        json_true: Color::Green,
        json_false: Color::Red,
        json_null: Color::Gray,
    }
);

colors!(PopupColors {
    bg: Color::Black,
    fg: Color::White,
    muted: Color::Gray,
    selected_bg: Color::DarkGray,
    selected_fg: Color::White,
});

/// A text and background color, each left alone when `auto`
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ColorPair {
    #[serde(deserialize_with = "auto_color")]
    pub fg: Option<Color>,
    #[serde(deserialize_with = "auto_color")]
    pub bg: Option<Color>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Theme {
    /// The container list and log view. `auto` is the terminal's own colors
    pub base: ColorPair,
    pub usage: UsageColors,
    pub state: StateColors,
    pub health: HealthColors,
    pub status: StatusColors,
    pub accent: AccentColors,
    /// The selected row. `auto` background is dark gray, or a shade of a light
    /// background. `auto` text keeps each cell's color
    pub selected: ColorPair,
    pub popup: PopupColors,
    pub search: SearchColors,
    pub logs: LogColors,
    /// Hyperlinks are underlined. `auto` adds no color
    #[serde(deserialize_with = "auto_color")]
    pub link: Option<Color>,
}

impl Theme {
    /// Loads a theme by name from the themes directory, or from a file path
    pub fn load(name: &str) -> Result<Self, String> {
        let dir = dirs::home_dir().map(|home| home.join(".config").join("dtop").join("themes"));
        Self::load_in(name, dir.as_deref())
    }

    /// The background dtop draws on, if its RGB value is known
    pub fn background(&self, terminal: Option<(u8, u8, u8)>) -> Option<(u8, u8, u8)> {
        match self.base.bg {
            None => terminal,
            Some(Color::Rgb(r, g, b)) => Some((r, g, b)),
            Some(_) => None,
        }
    }

    /// Whether `name` is a file path rather than a theme name
    pub fn is_path(name: &str) -> bool {
        let path = Path::new(name);
        path.components().count() > 1
            || path
                .extension()
                .is_some_and(|ext| ext == "yaml" || ext == "yml")
    }

    fn load_in(name: &str, dir: Option<&Path>) -> Result<Self, String> {
        if name == BUILT_IN {
            return Ok(Self::default());
        }

        let path = if Self::is_path(name) {
            PathBuf::from(name)
        } else {
            let dir = dir.ok_or("cannot find the home directory to load themes from")?;
            ["yaml", "yml"]
                .iter()
                .map(|ext| dir.join(format!("{name}.{ext}")))
                .find(|path| path.is_file())
                .ok_or_else(|| format!("theme '{name}' not found in {}", dir.display()))?
        };

        let contents = std::fs::read_to_string(&path)
            .map_err(|e| format!("failed to read theme {}: {e}", path.display()))?;
        Self::parse(&contents).map_err(|e| format!("failed to parse theme {}: {e}", path.display()))
    }

    fn parse(yaml: &str) -> Result<Self, serde_norway::Error> {
        // An empty or comment-only file is the built-in theme
        let theme: Option<Self> = serde_norway::from_str(yaml)?;
        Ok(theme.unwrap_or_default())
    }
}

// Log lines are styled where they are parsed, which has no access to `UiStyles`
static LOG_COLORS: OnceLock<LogColors> = OnceLock::new();

/// Sets the log colors. Call once, before any log line is read
pub fn set_log_colors(colors: LogColors) {
    let _ = LOG_COLORS.set(colors);
}

pub fn log_colors() -> LogColors {
    LOG_COLORS.get().copied().unwrap_or_default()
}

fn parse_color<E: serde::de::Error>(value: &str) -> Result<Color, E> {
    value
        .parse()
        .map_err(|_| E::custom(format!("invalid color '{value}'")))
}

fn color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Color, D::Error> {
    parse_color(&String::deserialize(deserializer)?)
}

fn auto_color<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Color>, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value == "auto" {
        return Ok(None);
    }
    parse_color(&value).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_hex_and_palette_indexes() {
        let theme = Theme::parse(
            "usage:\n  low: \"#5eff6c\"\n  medium: light_yellow\n  high: 208\nlink: cyan\n",
        )
        .unwrap();
        assert_eq!(theme.usage.low, Color::Rgb(0x5e, 0xff, 0x6c));
        assert_eq!(theme.usage.medium, Color::LightYellow);
        assert_eq!(theme.usage.high, Color::Indexed(208));
        assert_eq!(theme.link, Some(Color::Cyan));
    }

    #[test]
    fn missing_keys_keep_the_built_in_colors() {
        let theme = Theme::parse("state:\n  running: blue\nselected:\n  bg: auto\n").unwrap();
        let mut expected = Theme::default();
        expected.state.running = Color::Blue;
        assert_eq!(theme, expected);
    }

    #[test]
    fn empty_file_is_the_built_in_theme() {
        for yaml in ["", "# only a comment\n"] {
            assert_eq!(Theme::parse(yaml).unwrap(), Theme::default());
        }
    }

    #[test]
    fn rejects_bad_colors_and_unknown_keys() {
        for yaml in [
            "usage:\n  low: greenish\n",
            "usage:\n  lo: green\n",
            "usgae:\n  low: green\n",
            // An unquoted hex color is a YAML comment, which leaves no value
            "usage:\n  low: #5eff6c\n",
        ] {
            assert!(Theme::parse(yaml).is_err(), "{yaml:?} should be rejected");
        }
    }

    #[test]
    fn loads_by_name_and_by_path() {
        let dir = std::env::temp_dir().join(format!("dtop-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("mine.yml");
        std::fs::write(&path, "accent:\n  header: blue\n").unwrap();

        let by_name = Theme::load_in("mine", Some(&dir));
        let by_path = Theme::load_in(path.to_str().unwrap(), None);
        let missing = Theme::load_in("nope", Some(&dir));
        std::fs::remove_dir_all(&dir).unwrap();

        assert_eq!(by_name.unwrap().accent.header, Color::Blue);
        assert_eq!(by_path.unwrap().accent.header, Color::Blue);
        assert!(missing.unwrap_err().contains("theme 'nope' not found"));
    }

    #[test]
    fn background_follows_the_theme() {
        let terminal = Some((1, 2, 3));
        let mut theme = Theme::default();
        assert_eq!(theme.background(terminal), terminal);
        theme.base.bg = Some(Color::Rgb(4, 5, 6));
        assert_eq!(theme.background(terminal), Some((4, 5, 6)));
        theme.base.bg = Some(Color::Blue);
        assert_eq!(theme.background(terminal), None);
    }

    #[test]
    fn default_needs_no_file() {
        assert_eq!(Theme::load_in("default", None).unwrap(), Theme::default());
    }

    #[test]
    fn readme_example_shows_the_built_in_colors() {
        let readme = include_str!("../../README.md");
        let (_, section) = readme.split_once("\n## Themes\n").unwrap();
        let (_, block) = section.split_once("```yaml\n").unwrap();
        let (yaml, _) = block.split_once("```").unwrap();
        assert_eq!(Theme::parse(yaml).unwrap(), Theme::default());
    }
}
