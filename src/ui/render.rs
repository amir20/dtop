use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Alignment, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use crate::core::app_state::AppState;
use crate::core::theme::{ColorPair, Theme};
use crate::core::types::ViewState;

use crate::ui::action_menu::render_action_menu;
use crate::ui::column_selector::render_column_selector;
use crate::ui::container_list::{clip_to_width, render_container_list};
use crate::ui::details::render_details;
use crate::ui::help::render_help_popup;
use crate::ui::icons::{IconStyle, Icons};
use crate::ui::log_view::render_log_view;
use crate::ui::sort_selector::render_sort_selector;
use crate::ui::terminal_probe::is_light;

/// Pre-allocated styles to avoid recreation every frame
pub struct UiStyles {
    pub high: Style,
    pub medium: Style,
    pub low: Style,
    pub header: Style,
    pub border: Style,
    pub selected: Style,
    /// Rows marked for a bulk action
    pub marked: Style,
    pub search_bar: Style,
    pub icons: Icons,
    /// Style applied to OSC 8 hyperlinks. Deliberately only an underline: the
    /// name column sits next to color-coded status/metric columns, so a link
    /// color would compete with them.
    pub link: Style,
    /// Whether to render OSC 8 hyperlinks (resolved from `HyperlinkMode`).
    pub hyperlinks: bool,
    /// Whether to draw app logos before container names (`ui/app_logos.rs`)
    pub app_logos: bool,
    /// Whether the terminal's background is light, for picking logo artwork
    pub light_background: bool,
    /// Colors for what has no pre-built style above
    pub theme: Theme,
}

impl Default for UiStyles {
    fn default() -> Self {
        Self {
            high: Style::default(),
            medium: Style::default(),
            low: Style::default(),
            header: Style::default(),
            border: Style::default(),
            selected: Style::default(),
            marked: Style::default(),
            search_bar: Style::default(),
            icons: Icons::default(),
            link: Style::default(),
            hyperlinks: false,
            app_logos: false,
            light_background: false,
            theme: Theme::default(),
        }
        .with_theme(Theme::default())
    }
}

impl UiStyles {
    /// Applies a theme's colors. Call before `with_background`
    pub fn with_theme(mut self, theme: Theme) -> Self {
        let fg = |color| Style::default().fg(color);
        let bold = |color| fg(color).add_modifier(Modifier::BOLD);
        self.high = fg(theme.usage.high);
        self.medium = fg(theme.usage.medium);
        self.low = fg(theme.usage.low);
        self.header = bold(theme.accent.header);
        self.marked = bold(theme.accent.marked);
        self.search_bar = bold(theme.accent.search_bar);
        self.selected = Style::default()
            .bg(theme.selected.bg.unwrap_or(Color::DarkGray))
            .add_modifier(Modifier::BOLD);
        if let Some(color) = theme.selected.fg {
            self.selected = self.selected.fg(color);
        }
        self.link = Style::default().add_modifier(Modifier::UNDERLINED);
        if let Some(color) = theme.link {
            self.link = self.link.fg(color);
        }
        self.theme = theme;
        self
    }

    /// A popup's background. Its text keeps the terminal's color, except on a
    /// light terminal, where that is dark and can't be read on black. A theme
    /// with its own background says nothing about the terminal's, so it doesn't
    /// keep it either
    pub fn popup(&self) -> Style {
        let style = Style::default().bg(self.theme.popup.bg);
        let theme = &self.theme;
        if theme.popup.fg.is_none() && theme.base.bg.is_none() && !self.light_background {
            return style;
        }
        style.patch(self.popup_text())
    }

    /// Text of a popup menu
    pub fn popup_text(&self) -> Style {
        Style::default().fg(self.theme.popup.fg.unwrap_or(Color::White))
    }

    /// Hints and footers in popups
    pub fn popup_muted(&self) -> Style {
        Style::default().fg(self.theme.popup.muted)
    }

    /// The highlighted row of a popup menu
    pub fn popup_selected(&self) -> Style {
        Style::default()
            .bg(self.theme.popup.selected_bg)
            .fg(self.theme.popup.selected_fg)
            .add_modifier(Modifier::BOLD)
    }

    /// Create UiStyles with a specific icon style
    pub fn with_icon_style(icon_style: IconStyle) -> Self {
        Self {
            icons: Icons::new(icon_style),
            ..Default::default()
        }
    }

    /// Enable or disable OSC 8 hyperlink rendering
    pub fn with_hyperlinks(mut self, enabled: bool) -> Self {
        self.hyperlinks = enabled;
        self
    }

    /// Enable or disable app logos before container names
    pub fn with_app_logos(mut self, enabled: bool) -> Self {
        self.app_logos = enabled;
        self
    }

    /// Adapts the selection highlight to the terminal's background, if known.
    /// The default dark gray bar holds the theme's default text, which is dark
    /// on a light theme and can't be read there. No fixed text color fixes that
    /// (light themes' "white" is often a mid gray), so on a light background the
    /// bar is the background itself, slightly darkened, under the usual text.
    pub fn with_background(mut self, background: Option<(u8, u8, u8)>) -> Self {
        let light = background.filter(|&bg| is_light(bg));
        self.light_background = light.is_some();
        if let Some((r, g, b)) = light
            && self.theme.selected.bg.is_none()
        {
            let darken = |c: u8| (u16::from(c) * 85 / 100) as u8;
            self.selected = self
                .selected
                .bg(Color::Rgb(darken(r), darken(g), darken(b)));
        }
        self
    }
}

/// Gives the theme's base colors to cells that would show the terminal's. A pass
/// over the drawn cells, since log lines reset colors with their own ANSI codes
pub(crate) fn fill_base_colors(buffer: &mut Buffer, area: Rect, styles: &UiStyles) {
    let ColorPair { fg, bg } = styles.theme.base;
    if fg.is_none() && bg.is_none() {
        return;
    }
    for position in area.positions() {
        let cell = &mut buffer[position];
        if let Some(fg) = fg
            && cell.fg == Color::Reset
        {
            cell.fg = fg;
        }
        if let Some(bg) = bg
            && cell.bg == Color::Reset
        {
            cell.bg = bg;
        }
    }
}

/// Cleans up expired connection errors and notifications. Call this from the event loop, not during rendering.
pub fn cleanup_expired_errors(state: &mut AppState) {
    state
        .connection_errors
        .retain(|_, (_, timestamp)| timestamp.elapsed().as_secs() < 10);

    // Clear expired notifications
    state.clear_expired_notification();

    state.prune_stale_bulk_progress();
}

/// Renders the main UI - either container list, log view, or action menu
pub fn render_ui(f: &mut Frame, state: &mut AppState, styles: &UiStyles) {
    let size = f.area();
    state.log_links.clear();

    // Render main content
    match &state.view_state {
        ViewState::ContainerList | ViewState::SearchMode => {
            let show_host_column = state.has_multiple_hosts();
            render_container_list(f, size, state, styles, show_host_column);
        }
        ViewState::LogView(container_key) => {
            let container_key = container_key.clone();
            render_log_view(f, size, &container_key, state, styles);
        }
        ViewState::ColumnSelector | ViewState::SortSelector => {
            let show_host_column = state.has_multiple_hosts();
            render_container_list(f, size, state, styles, show_host_column);
            if state.view_state == ViewState::ColumnSelector {
                render_column_selector(f, state, styles);
            } else {
                render_sort_selector(f, state, styles);
            }
        }
        ViewState::ActionMenu(_) | ViewState::BulkActionMenu => {
            // First render the container list in the background
            let show_host_column = state.has_multiple_hosts();
            render_container_list(f, size, state, styles, show_host_column);

            // Then render the action menu on top
            render_action_menu(f, state, styles);
        }
        ViewState::Details(_) => {
            let show_host_column = state.has_multiple_hosts();
            render_container_list(f, size, state, styles, show_host_column);
            render_details(f, state, styles);
        }
    }

    // Render search bar overlay if in SearchMode OR if there's an active filter
    let log_search = match &state.view_state {
        ViewState::LogView(_) => state.log_state.as_ref().and_then(|s| s.search.as_ref()),
        _ => None,
    };
    let show_search_bar = state.view_state == ViewState::SearchMode
        || (!state.search_input.value().is_empty() && state.view_state == ViewState::ContainerList)
        || log_search.is_some();

    if show_search_bar {
        let search_area = ratatui::layout::Rect {
            x: size.x,
            y: size.y + size.height.saturating_sub(1),
            width: size.width,
            height: 1,
        };
        render_search_bar(f, search_area, state, styles);
    }

    // Render help popup on top if shown
    if state.show_help {
        render_help_popup(f, styles);
    }

    // Render disconnected-host and connection error notifications in top right corner
    render_status_notifications(f, state, styles);

    // Render notification (save/reset confirmations) at the bottom
    render_notification(f, state, styles);
}

/// Renders the search bar at the bottom of the screen (vi-style)
fn render_search_bar(
    f: &mut Frame,
    area: ratatui::layout::Rect,
    state: &AppState,
    styles: &UiStyles,
) {
    use ratatui::text::{Line, Span};

    // The log view has its own search; everywhere else it is the container filter
    let log_search = match &state.view_state {
        ViewState::LogView(_) => state.log_state.as_ref().and_then(|s| s.search.as_ref()),
        _ => None,
    };
    let input = log_search.map_or(&state.search_input, |search| &search.input);

    // Determine if we're in search mode (editing) or filter mode (applied)
    let is_editing = match log_search {
        Some(search) => search.editing,
        None => state.view_state == ViewState::SearchMode,
    };

    let search_text = if is_editing {
        // In search mode: show "/" prefix for editing
        format!("/{}", input.value())
    } else if log_search.is_some() {
        format!("Search: {}  (n next, N previous, Esc clear)", input.value())
    } else {
        // Filter applied: show "Filtering: " prefix
        format!("Filtering: {}", input.value())
    };

    // Create a paragraph with the search text using the search_bar style
    let search_widget = Paragraph::new(Line::from(vec![Span::styled(
        search_text,
        styles.search_bar,
    )]));

    f.render_widget(search_widget, area);

    // Only show cursor if we're in search mode (editing)
    if is_editing {
        // Set the cursor position for the input
        // Cursor should be after the '/' and the current input text
        let cursor_x = area.x + 1 + input.visual_cursor() as u16;
        let cursor_y = area.y;

        // Make cursor visible at the input position
        f.set_cursor_position((cursor_x, cursor_y));
    }
}

/// Renders reconnecting banners and connection error notifications in the top
/// right corner, stacked vertically.
fn render_status_notifications(f: &mut Frame, state: &AppState, styles: &UiStyles) {
    if state.connection_errors.is_empty() && state.disconnected_hosts.is_empty() {
        return;
    }

    let screen_area = f.area();

    let warning = Style::default().fg(styles.theme.status.warning);
    let error = Style::default().fg(styles.theme.status.error);

    // Stack notifications vertically from the top
    let mut y_offset = 0;

    // Hosts whose connection dropped and that are being retried in the background.
    // Shown persistently (unlike errors, which expire) until the host comes back.
    for host_id in &state.disconnected_hosts {
        let text = format!("⟳ {host_id}: connection lost, reconnecting…");
        let width = (text.chars().count() + 4).min(80) as u16;
        let height = 3;

        let area = Rect {
            x: screen_area.width.saturating_sub(width),
            y: y_offset,
            width,
            height,
        };

        let widget = Paragraph::new(Line::from(vec![Span::styled(
            text,
            warning.add_modifier(Modifier::BOLD),
        )]))
        .block(Block::default().borders(Borders::ALL).border_style(warning))
        .alignment(Alignment::Left);

        f.render_widget(widget, area);

        y_offset += height;
    }

    for (host_id, (error_msg, _)) in &state.connection_errors {
        // Shorten the error message if it's too long and build error text directly
        let error_text = if error_msg.len() > 80 {
            format!("✗ {}: {}...", host_id, clip_to_width(error_msg, 77).0)
        } else {
            format!("✗ {host_id}: {error_msg}")
        };
        let error_width = (error_text.len() + 4).min(80) as u16; // +4 for borders and padding
        let error_height = 3; // Border + text + border

        // Position in top right corner, stacked vertically
        let error_area = Rect {
            x: screen_area.width.saturating_sub(error_width),
            y: y_offset,
            width: error_width,
            height: error_height,
        };

        // Create error notification
        let error_widget = Paragraph::new(Line::from(vec![Span::styled(
            error_text,
            error.add_modifier(Modifier::BOLD),
        )]))
        .block(Block::default().borders(Borders::ALL).border_style(error))
        .alignment(Alignment::Left);

        f.render_widget(error_widget, error_area);

        y_offset += error_height;
    }
}

/// Renders notification messages (save/reset confirmations) at the bottom center
fn render_notification(f: &mut Frame, state: &AppState, styles: &UiStyles) {
    use std::time::Instant;

    let Some((message, expiry)) = &state.notification else {
        return;
    };

    // Don't render if expired
    if Instant::now() > *expiry {
        return;
    }

    let screen_area = f.area();
    let message_width = (message.len() + 4).min(screen_area.width as usize) as u16;

    // Position at bottom center, above any search bar
    let y_pos = screen_area.height.saturating_sub(3);
    let x_pos = (screen_area.width.saturating_sub(message_width)) / 2;

    let notification_area = Rect {
        x: x_pos,
        y: y_pos,
        width: message_width,
        height: 3,
    };

    // Use different styling based on whether it's a confirmation prompt
    let color = if state.reset_confirm_pending {
        styles.theme.status.warning
    } else if state.notification_is_error {
        styles.theme.status.error
    } else {
        styles.theme.status.success
    };
    let border_style = Style::default().fg(color);
    let text_style = Style::default().fg(color).add_modifier(Modifier::BOLD);

    let notification_widget = Paragraph::new(Line::from(vec![Span::styled(message, text_style)]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style),
        )
        .alignment(Alignment::Center);

    f.render_widget(notification_widget, notification_area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn light_background_lightens_the_selection_bar() {
        let styles = UiStyles::default().with_background(Some((255, 255, 255)));
        assert_eq!(styles.selected.bg, Some(Color::Rgb(216, 216, 216)));
        // The theme's text colors are kept, so the CPU/memory colors still show
        assert_eq!(styles.selected.fg, None);
    }

    #[test]
    fn popup_text_is_readable_with_a_dark_theme_on_a_light_terminal() {
        let mut theme = Theme::default();
        theme.base.bg = Some(Color::Rgb(22, 24, 26));
        let styles = UiStyles::default()
            .with_theme(theme)
            .with_background(theme.background(Some((255, 255, 255))));
        assert_eq!(styles.popup().fg, Some(Color::White));
    }

    #[test]
    fn dark_or_unknown_background_keeps_the_dark_gray_bar() {
        for background in [Some((30, 30, 30)), None] {
            let styles = UiStyles::default().with_background(background);
            assert_eq!(styles.selected, UiStyles::default().selected);
            assert_eq!(styles.selected.bg, Some(Color::DarkGray));
        }
    }
}
