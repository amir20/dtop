//! Color themes, loaded from `~/.config/dtop/themes/<name>.yaml`.
//!
//! Every key is optional. A missing key keeps the built-in color.
//! A light and a dark theme can be named, to follow the terminal.

use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use ratatui::style::Color;
use serde::{Deserialize, Deserializer, Serialize};

use crate::ui::terminal_probe::is_light;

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

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PopupColors {
    #[serde(deserialize_with = "color")]
    pub bg: Color,
    /// `auto` is white, but details keep the terminal's text color on a dark
    /// terminal
    #[serde(deserialize_with = "auto_color")]
    pub fg: Option<Color>,
    #[serde(deserialize_with = "color")]
    pub muted: Color,
    #[serde(deserialize_with = "color")]
    pub selected_bg: Color,
    #[serde(deserialize_with = "color")]
    pub selected_fg: Color,
}

impl Default for PopupColors {
    fn default() -> Self {
        Self {
            bg: Color::Black,
            fg: None,
            muted: Color::Gray,
            selected_bg: Color::DarkGray,
            selected_fg: Color::White,
        }
    }
}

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
            expand_home(name)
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

/// A path with a leading `~/` resolved, which no shell does for the config file
fn expand_home(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

/// What `--theme` or the config's `theme` names: one theme, or one for a light
/// terminal and one for a dark one
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ThemeChoice {
    Pair {
        light: String,
        dark: String,
    },
    /// A theme name or path, or `light:<name>,dark:<name>`
    Name(String),
    /// Anything else, kept so that a config with another tool's `theme` key
    /// still loads
    Other(serde_norway::Value),
}

impl ThemeChoice {
    /// The names of the light and the dark theme
    fn names(&self) -> Result<(&str, &str), String> {
        let value = match self {
            Self::Pair { light, dark } => return Ok((light, dark)),
            Self::Name(value) => value,
            Self::Other(_) => {
                return Err("`theme` must be a name, or a `light` and `dark` pair".to_string());
            }
        };
        if !value.starts_with("light:") && !value.starts_with("dark:") {
            return Ok((value, value));
        }
        let (mut light, mut dark) = (None, None);
        for part in value.split(',') {
            match part.split_once(':') {
                Some(("light", name)) => light = Some(name),
                Some(("dark", name)) => dark = Some(name),
                _ => return Err(format!("invalid theme '{value}'")),
            }
        }
        light
            .zip(dark)
            .ok_or_else(|| format!("theme '{value}' needs both light:<name> and dark:<name>"))
    }

    /// The `--theme` value for a dtop that may start in another directory
    pub fn to_arg(&self) -> Result<String, String> {
        let absolute = |name: &str| match std::path::absolute(expand_home(name)) {
            Ok(path) if Theme::is_path(name) => path.to_string_lossy().into_owned(),
            _ => name.to_string(),
        };
        let (light, dark) = self.names()?;
        Ok(if light == dark {
            absolute(light)
        } else {
            format!("light:{},dark:{}", absolute(light), absolute(dark))
        })
    }
}

/// The loaded themes. Both are the same unless a pair was named
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Themes {
    pub light: Theme,
    pub dark: Theme,
}

impl Themes {
    pub fn load(choice: &ThemeChoice) -> Result<Self, String> {
        let (light, dark) = choice.names()?;
        Ok(Self {
            light: Theme::load(light)?,
            dark: Theme::load(dark)?,
        })
    }

    /// Whether the terminal's background picks between two different themes
    pub fn follows_terminal(&self) -> bool {
        self.light != self.dark
    }

    /// The theme for a terminal background. Dark if the terminal didn't say
    pub fn pick(&self, background: Option<(u8, u8, u8)>) -> Theme {
        if background.is_some_and(is_light) {
            self.light
        } else {
            self.dark
        }
    }
}

/// The themes to use, from `--theme` or the config
#[derive(Debug, Default)]
pub struct ThemeSetup {
    pub themes: Themes,
    /// `--theme` for the dtop that runs in a pane
    pub pane_arg: Option<String>,
    /// Why the config's theme is not in use
    pub warning: Option<String>,
}

impl ThemeSetup {
    /// A bad `--theme` is an error. A bad theme in the config only warns, since
    /// dtop reads `./config.yaml`, which may be another tool's
    pub fn load(flag: Option<String>, config: Option<&ThemeChoice>) -> Result<Self, String> {
        let load = |choice: &ThemeChoice| {
            Ok::<_, String>(Self {
                themes: Themes::load(choice)?,
                pane_arg: Some(choice.to_arg()?),
                warning: None,
            })
        };
        match (flag, config) {
            (Some(value), _) => load(&ThemeChoice::Name(value)),
            (None, Some(choice)) => Ok(load(choice).unwrap_or_else(|mut error| {
                // The warning is one line, so keep paths short
                if let Some(home) = dirs::home_dir().as_deref().and_then(Path::to_str) {
                    error = error.replace(home, "~");
                }
                Self {
                    warning: Some(format!("Theme ignored: {error}")),
                    ..Self::default()
                }
            })),
            (None, None) => Ok(Self::default()),
        }
    }
}

// Log lines are styled where they are parsed, which has no access to `UiStyles`
static LOG_COLORS: RwLock<Option<LogColors>> = RwLock::new(None);

/// Sets the colors for log lines formatted from now on
pub fn set_log_colors(colors: LogColors) {
    if let Ok(mut current) = LOG_COLORS.write() {
        *current = Some(colors);
    }
}

// Whether a light/dark switch can change the log colors while dtop runs
static LOG_COLORS_CAN_CHANGE: AtomicBool = AtomicBool::new(false);

pub fn set_log_colors_can_change(can_change: bool) {
    LOG_COLORS_CAN_CHANGE.store(can_change, Ordering::Relaxed);
}

/// Whether log lines must keep what they need to be colored again
pub fn log_colors_can_change() -> bool {
    LOG_COLORS_CAN_CHANGE.load(Ordering::Relaxed)
}

pub fn log_colors() -> LogColors {
    LOG_COLORS
        .read()
        .ok()
        .and_then(|current| *current)
        .unwrap_or_default()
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
    fn a_path_can_start_with_the_home_directory() {
        let home = dirs::home_dir().unwrap();
        assert_eq!(expand_home("~/mine.yaml"), home.join("mine.yaml"));
        assert_eq!(expand_home("/a/~/b.yaml"), PathBuf::from("/a/~/b.yaml"));
        // A pane's dtop gets the same file
        let arg = ThemeChoice::Name("~/mine.yaml".to_string()).to_arg();
        assert_eq!(arg.unwrap(), home.join("mine.yaml").to_string_lossy());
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
    fn a_choice_names_one_theme_or_a_pair() {
        let name = |value: &str| ThemeChoice::Name(value.to_string());
        assert_eq!(name("mine").names(), Ok(("mine", "mine")));
        assert_eq!(name("dark:night,light:day").names(), Ok(("day", "night")));
        assert!(name("light:day").names().is_err());
        assert!(name("light:day,night").names().is_err());

        let pair: ThemeChoice = serde_norway::from_str("{ light: day, dark: night }").unwrap();
        assert_eq!(pair.names(), Ok(("day", "night")));
        assert_eq!(pair.to_arg().unwrap(), "light:day,dark:night");
        assert_eq!(name("mine").to_arg().unwrap(), "mine");
    }

    #[test]
    fn picks_the_theme_for_the_background() {
        let mut themes = Themes::default();
        assert!(!themes.follows_terminal());
        themes.light.accent.header = Color::Blue;
        assert!(themes.follows_terminal());
        assert_eq!(themes.pick(Some((255, 255, 255))), themes.light);
        assert_eq!(themes.pick(Some((22, 24, 26))), themes.dark);
        assert_eq!(themes.pick(None), themes.dark);
    }

    #[test]
    fn a_bad_theme_in_the_config_only_warns() {
        for yaml in ["/no/such/theme.yaml", "[one, two]", "{ light: day }", "3"] {
            let choice: ThemeChoice = serde_norway::from_str(yaml).unwrap();
            let setup = ThemeSetup::load(None, Some(&choice)).unwrap();
            assert_eq!(setup.themes, Themes::default(), "{yaml}");
            assert_eq!(setup.pane_arg, None, "{yaml}");
            assert!(
                setup.warning.unwrap().starts_with("Theme ignored: "),
                "{yaml}"
            );
        }
    }

    #[test]
    fn a_bad_theme_flag_is_an_error() {
        let config = ThemeChoice::Name("default".to_string());
        let flag = Some("/no/such/theme.yaml".to_string());
        assert!(ThemeSetup::load(flag, Some(&config)).is_err());

        let setup = ThemeSetup::load(None, Some(&config)).unwrap();
        assert_eq!(setup.warning, None);
        assert_eq!(setup.pane_arg.as_deref(), Some("default"));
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
