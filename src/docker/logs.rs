use std::collections::VecDeque;

use ansi_to_tui::IntoText;
use bollard::container::LogOutput;
use bollard::errors::Error as BollardError;
use bollard::query_parameters::LogsOptions;
use chrono::{DateTime, Utc};
use futures_util::stream::{Stream, StreamExt};
use ratatui::text::{Line, Span, Text};

use crate::core::theme;
use crate::core::types::{AppEvent, ContainerKey, EventSender};
use crate::docker::connection::DockerHost;
use crate::docker::json_formatter;
use crate::docker::timestamp_prefix::duplicate_timestamp;

/// Columns dtop's timestamp and the space after it take in a formatted line
pub const TIMESTAMP_COLUMNS: usize = 20;

/// Backoff while waiting to re-open a follow stream, as for stats streams
const INITIAL_FOLLOW_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(1);
const MAX_FOLLOW_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

/// Reads a Docker log stream line by line.
///
/// A container with a TTY has unframed output, which bollard hands over as it
/// arrives (`LogOutput::Console`): one chunk can hold many lines, or end partway
/// through one. Without a TTY each item is already a single log message.
struct LogLines<S> {
    stream: S,
    /// Unframed output not returned yet
    buffer: Vec<u8>,
    /// How much of `buffer` is known to hold no newline
    scanned: usize,
}

impl<S: Stream<Item = Result<LogOutput, BollardError>> + Unpin> LogLines<S> {
    fn new(stream: S) -> Self {
        Self {
            stream,
            buffer: Vec::new(),
            scanned: 0,
        }
    }

    async fn next(&mut self) -> Option<Result<String, BollardError>> {
        loop {
            if let Some(i) = self.buffer[self.scanned..].iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=self.scanned + i).collect();
                self.scanned = 0;
                return Some(Ok(to_line(&line)));
            }
            self.scanned = self.buffer.len();

            match self.stream.next().await {
                Some(Ok(LogOutput::Console { message })) => self.buffer.extend_from_slice(&message),
                Some(Ok(output)) => return Some(Ok(to_line(output.as_ref()))),
                Some(Err(e)) => return Some(Err(e)),
                // The last line may have no newline
                None if self.buffer.is_empty() => return None,
                None => {
                    self.scanned = 0;
                    return Some(Ok(to_line(&std::mem::take(&mut self.buffer))));
                }
            }
        }
    }
}

fn to_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace('\r', "")
}

/// A parsed log entry with timestamp and ANSI-parsed content
#[derive(Clone, Debug)]
pub struct LogEntry {
    pub timestamp: DateTime<Utc>,
    /// Parsed ANSI text ready for rendering, as the app printed it
    pub text: Text<'static>,
    /// `text` without the timestamp the app printed at the start of the line,
    /// when that repeats `timestamp` (see `timestamp_prefix`). Shown next to
    /// dtop's own timestamp, so the line carries the time once.
    pub without_own_timestamp: Option<Text<'static>>,
    /// The message of a JSON line, to color it again when the theme changes.
    /// Only kept when it can (`theme::log_colors_can_change`)
    json: Option<Box<str>>,
}

impl LogEntry {
    /// Format this log entry into a styled Line suitable for a ratatui Paragraph.
    ///
    /// With `show_timestamp`, dtop's timestamp leads and the app's duplicate of
    /// it stays hidden. Without, the line reads as the app printed it.
    /// `repeats_previous` dims the timestamp: the line shares its second with
    /// the one above, as the rows of a stack trace or a table do.
    pub fn format(&self, show_timestamp: bool, repeats_previous: bool) -> Line<'static> {
        use chrono::Local;
        use ratatui::style::{Modifier, Style};

        let colors = theme::log_colors();

        let mut line_spans = Vec::new();
        let mut text = &self.text;
        if show_timestamp {
            let local_timestamp = self.timestamp.with_timezone(&Local);
            let timestamp_str = local_timestamp.format("%Y-%m-%d %H:%M:%S").to_string();
            debug_assert_eq!(timestamp_str.len() + 1, TIMESTAMP_COLUMNS);
            let style = if repeats_previous {
                Style::new().fg(colors.timestamp_repeated)
            } else {
                Style::new()
                    .fg(colors.timestamp)
                    .add_modifier(Modifier::BOLD)
            };
            line_spans.push(Span::styled(timestamp_str, style));
            line_spans.push(Span::raw(" "));
            text = self.without_own_timestamp.as_ref().unwrap_or(text);
        }

        if let Some(text_line) = text.lines.first() {
            line_spans.extend(text_line.spans.iter().cloned());
        }

        Line::from(line_spans)
    }

    /// Whether this entry would show the same timestamp as `previous`
    pub fn repeats(&self, previous: Option<&LogEntry>) -> bool {
        previous.is_some_and(|p| p.timestamp.timestamp() == self.timestamp.timestamp())
    }

    /// Parse a Docker log line with RFC3339 timestamp
    /// Format: "2025-10-28T12:34:56.789Z message content"
    pub fn parse(log_line: &str) -> Option<Self> {
        let (timestamp, message) = split_timestamp(log_line)?;
        // Leading spaces are the app's indentation
        let message = message.trim_end();

        // Format JSON objects and arrays. A bare `42`, `true` or `{}` has no
        // fields to lay out and is shown as printed
        if message.trim_start().starts_with(['{', '['])
            && let Ok(json_value) = serde_json::from_str::<serde_json::Value>(message)
            && !matches!(&json_value, serde_json::Value::Object(map) if map.is_empty())
            && !matches!(&json_value, serde_json::Value::Array(items) if items.is_empty())
        {
            return Some(LogEntry {
                timestamp,
                text: json_formatter::format_json_as_text(&json_value),
                without_own_timestamp: None,
                json: theme::log_colors_can_change().then(|| message.into()),
            });
        }

        // Not JSON, try ANSI parsing for colored text. Any coloring of the
        // duplicate timestamp is closed inside the cut, so what is left
        // parses on its own.
        let without_own_timestamp = duplicate_timestamp(message, timestamp.timestamp_millis())
            .map(|cut| ansi_text(&format!("{}{}", &message[..cut.start], &message[cut.end..])));

        Some(LogEntry {
            timestamp,
            text: ansi_text(message),
            without_own_timestamp,
            json: None,
        })
    }

    /// Colors a JSON line with the current log colors
    pub fn restyle(&mut self) {
        if let Some(message) = &self.json
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(message)
        {
            self.text = json_formatter::format_json_as_text(&value);
        }
    }
}

/// Splits a line at the space between Docker's RFC3339 timestamp and the message
fn split_timestamp(log_line: &str) -> Option<(DateTime<Utc>, &str)> {
    let (timestamp, message) = log_line.split_once(' ')?;
    let timestamp = DateTime::parse_from_rfc3339(timestamp).ok()?;
    Some((timestamp.with_timezone(&Utc), message))
}

fn ansi_text(message: &str) -> Text<'static> {
    let mut text = message
        .as_bytes()
        .into_text()
        .unwrap_or_else(|_| Text::from(message.to_string()));
    if message.contains('\t') {
        text.lines.iter_mut().for_each(expand_tabs);
    }
    text
}

/// Replaces each tab with spaces up to the next multiple of `TAB_WIDTH`
/// columns, counted from the start of the message. A terminal cell can't hold
/// a tab, so ratatui would draw nothing for one and run the fields together.
fn expand_tabs(line: &mut Line<'static>) {
    const TAB_WIDTH: usize = 8;
    let mut column = 0;
    for span in &mut line.spans {
        if !span.content.contains('\t') {
            column += span.width();
            continue;
        }
        let mut expanded = String::with_capacity(span.content.len() + TAB_WIDTH);
        for c in span.content.chars() {
            if c == '\t' {
                let spaces = TAB_WIDTH - column % TAB_WIDTH;
                expanded.extend(std::iter::repeat_n(' ', spaces));
                column += spaces;
            } else {
                expanded.push(c);
                column += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            }
        }
        span.content = expanded.into();
    }
}

/// Fetches the page of logs before `before_timestamp`.
///
/// Docker can't read backwards, so this asks for a time window: as long as the
/// oldest loaded page took (`before_timestamp` to `page_end`) plus some slack,
/// widened until it holds a page or reaches the container's creation.
pub async fn fetch_older_logs(
    host: DockerHost,
    container_id: String,
    before_timestamp: DateTime<Utc>,
    page_end: DateTime<Utc>,
    container_created: Option<DateTime<Utc>>,
    batch_size: usize,
    tx: EventSender,
) {
    // Each widening reads the log again, so few steps beat a snug window: from
    // seconds to years takes about 14
    const EXPANSION_FACTOR: i32 = 4;
    const DENSITY_BUFFER: f64 = 1.2; // 20% buffer
    const FALLBACK_WINDOW_MINUTES: i64 = 5;

    let key = ContainerKey::new(host.host_id.clone(), container_id.clone());
    let created = container_created.unwrap_or(DateTime::UNIX_EPOCH);

    let page_seconds = (page_end - before_timestamp).num_seconds();
    let mut window = if page_seconds > 0 {
        chrono::Duration::seconds((page_seconds as f64 * DENSITY_BUFFER) as i64)
    } else {
        chrono::Duration::minutes(FALLBACK_WINDOW_MINUTES)
    };

    loop {
        let since = (before_timestamp - window).max(created);
        let reached_start = since == created;

        let options = Some(LogsOptions {
            follow: false,
            stdout: true,
            stderr: true,
            timestamps: true,
            // NOTE: Bollard's LogsOptions uses i32 for timestamps, which will overflow in 2038.
            // This is a limitation of the bollard-stubs API. Track upstream for i64 support.
            since: since.timestamp() as i32,
            // Docker only filters by whole seconds, so ask for the whole boundary
            // second and trim to the exact timestamp below. Stopping a second
            // early skipped every unloaded line that shared the oldest loaded
            // line's second — for a burst, all of the remaining history.
            until: (before_timestamp.timestamp() + 1) as i32,
            ..Default::default()
        });

        let mut log_stream = LogLines::new(host.docker.logs(&container_id, options));
        // Only the newest page, plus one line to tell that there is more: a
        // window can hold millions of lines (a burst at startup). Formatted at
        // the end, so the lines pushed out cost no parsing
        let mut page = VecDeque::with_capacity(batch_size + 1);

        while let Some(log_result) = log_stream.next().await {
            match log_result {
                Ok(log_line) => {
                    // Strictly older: a distinct line stamped with exactly the
                    // boundary line's nanosecond would be skipped. Docker's
                    // nanosecond stamps make that vanishingly rare; accepted.
                    if split_timestamp(&log_line).is_some_and(|(ts, _)| ts < before_timestamp) {
                        if page.len() > batch_size {
                            page.pop_front();
                        }
                        page.push_back(log_line);
                    }
                }
                Err(e) => {
                    // Widening the window on a broken read would end in "no
                    // more history". What arrived is the oldest part of the
                    // window, so prepending it would leave a gap: send nothing
                    // and keep the cursor, so the next scroll retries
                    tracing::warn!("Failed to fetch older logs for {container_id}: {e}");
                    let _ = tx
                        .send(AppEvent::LogBatchPrepend(key, Vec::new(), true))
                        .await;
                    return;
                }
            }
        }

        tracing::debug!(
            "Fetched {} older logs (since {since} until {before_timestamp})",
            page.len()
        );

        if page.len() >= batch_size || reached_start {
            // Reaching the start isn't the end of the history while a page can't hold it
            let has_more = page.len() > batch_size || !reached_start;
            let logs = page
                .iter()
                .skip(page.len().saturating_sub(batch_size))
                .filter_map(|line| LogEntry::parse(line))
                .collect();
            let _ = tx
                .send(AppEvent::LogBatchPrepend(key, logs, has_more))
                .await;
            return;
        }

        window = window * EXPANSION_FACTOR;
    }
}

/// Streams logs from a container in real-time
/// Fetches recent logs initially (for pagination), then streams new logs line by line
pub async fn stream_container_logs(host: DockerHost, container_id: String, tx: EventSender) {
    let key = ContainerKey::new(host.host_id.clone(), container_id.clone());

    const INITIAL_BATCH_SIZE: usize = 1000;
    let opened_at = Utc::now();

    // Phase 1: Fetch initial batch (most recent 1000 logs)
    let historical_options = Some(LogsOptions {
        follow: false,                         // Don't follow, just get existing logs
        stdout: true,                          // Include stdout
        stderr: true,                          // Include stderr
        timestamps: true,                      // Include timestamps
        tail: format!("{INITIAL_BATCH_SIZE}"), // Get most recent N logs
        ..Default::default()
    });

    let mut historical_stream = LogLines::new(host.docker.logs(&container_id, historical_options));
    let mut historical_logs = Vec::new();
    let mut last_timestamp: Option<DateTime<Utc>> = None;

    // Collect initial batch of logs
    while let Some(log_result) = historical_stream.next().await {
        match log_result {
            Ok(log_line) => {
                if let Some(log_entry) = LogEntry::parse(&log_line) {
                    last_timestamp = Some(log_entry.timestamp);
                    historical_logs.push(log_entry);
                }
            }
            Err(_) => break,
        }
    }

    // Determine if there might be more historical logs
    // If we got a full batch, assume there might be more
    let has_more_history = historical_logs.len() >= INITIAL_BATCH_SIZE;

    // Send initial batch as LogBatchPrepend
    if !historical_logs.is_empty()
        && tx
            .send(AppEvent::LogBatchPrepend(
                key.clone(),
                historical_logs,
                has_more_history,
            ))
            .await
            .is_err()
    {
        return; // Channel closed
    }

    // Phase 2: Stream new logs from after the last timestamp. The follow
    // stream ends whenever the container stops (or the daemon restarts), so it
    // is re-opened from the last line seen once the container runs again.
    let mut delay = INITIAL_FOLLOW_RETRY_DELAY;
    loop {
        // Fixed per stream, so stdout/stderr lines a little out of order still show
        let shown_until = last_timestamp;
        let streaming_options = Some(LogsOptions {
            follow: true, // Stream logs in real-time
            stdout: true, // Include stdout
            stderr: true, // Include stderr
            timestamps: true,
            // NOTE: Bollard's LogsOptions uses i32 for timestamps (Y2038 limitation)
            // Whole seconds only, so this replays the rest of the last
            // log's second; those lines are skipped below (strictly newer, with the
            // same accepted equal-nanosecond caveat as `fetch_older_logs`).
            // With no line yet, `opened_at`: 0 would replay the whole history.
            since: last_timestamp.unwrap_or(opened_at).timestamp() as i32,
            ..Default::default()
        });

        let mut log_stream = LogLines::new(host.docker.logs(&container_id, streaming_options));

        while let Some(log_result) = log_stream.next().await {
            match log_result {
                Ok(log_line) => {
                    if let Some(log_entry) = LogEntry::parse(&log_line)
                        && shown_until.is_none_or(|last| log_entry.timestamp > last)
                    {
                        last_timestamp = last_timestamp.max(Some(log_entry.timestamp));
                        delay = INITIAL_FOLLOW_RETRY_DELAY;
                        if tx
                            .send(AppEvent::LogLine(key.clone(), log_entry))
                            .await
                            .is_err()
                        {
                            return; // Channel closed, stop streaming
                        }
                    }
                }
                // The daemon refused (e.g. a log driver that can't be read):
                // retrying would fail the same way every few seconds
                Err(
                    e @ bollard::errors::Error::DockerResponseServerError {
                        status_code: 400..=499 | 501,
                        ..
                    },
                ) => {
                    tracing::warn!("Log stream for {container_id} refused: {e}");
                    // Said in the view, which would otherwise stay empty
                    let line = format!("{} dtop: {e}", Utc::now().to_rfc3339());
                    if let Some(entry) = LogEntry::parse(&line) {
                        let _ = tx.send(AppEvent::LogLine(key, entry)).await;
                    }
                    return;
                }
                Err(e) => {
                    tracing::warn!("Log stream for {container_id} broke: {e}");
                    break;
                }
            }
        }

        // Wait for the container to run again; a removed one ends the view's stream
        loop {
            if tx.is_closed() {
                return;
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(MAX_FOLLOW_RETRY_DELAY);
            match host
                .docker
                .inspect_container(
                    &container_id,
                    None::<bollard::query_parameters::InspectContainerOptions>,
                )
                .await
            {
                Ok(inspect)
                    if inspect
                        .state
                        .as_ref()
                        .and_then(|s| s.running)
                        .unwrap_or(false) =>
                {
                    break;
                }
                Err(bollard::errors::Error::DockerResponseServerError {
                    status_code: 404, ..
                }) => return,
                // Stopped, or the daemon is unreachable: keep waiting
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Unframed (TTY) output arrives in arbitrary chunks: several lines in one,
    /// or a line, even a character, split across two
    #[tokio::test]
    async fn test_unframed_chunks_are_split_into_lines() {
        let chunks = ["one\r\ntwo\r\nthr".as_bytes(), b"ee \xc3", b"\xa9\r\nlast"];
        let mut lines = LogLines::new(futures_util::stream::iter(chunks.map(|chunk| {
            Ok(LogOutput::Console {
                message: chunk.to_vec().into(),
            })
        })));

        let mut read = Vec::new();
        while let Some(line) = lines.next().await {
            read.push(line.unwrap());
        }
        assert_eq!(read, ["one\n", "two\n", "three é\n", "last"]);
    }

    fn plain(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// The app's copy of Docker's timestamp is hidden behind dtop's, and comes
    /// back (with its own coloring) when dtop's is turned off
    #[test]
    fn test_duplicate_timestamp_shows_once() {
        let entry = LogEntry::parse(
            "2025-10-28T12:34:56.789Z \x1b[90m2025-10-28T12:34:56Z\x1b[0m INF Starting server",
        )
        .unwrap();

        let with = plain(&entry.format(true, false));
        assert!(with.ends_with(":56 INF Starting server"), "{with}");
        assert_eq!(with.matches("2025-10-2").count(), 1, "{with}");

        let without = entry.format(false, false);
        assert_eq!(plain(&without), "2025-10-28T12:34:56Z INF Starting server");
        assert_ne!(without.spans[0].style, ratatui::style::Style::default());
    }

    /// Tabs become spaces up to the next tab stop, also across colored spans
    #[test]
    fn test_tabs_expand_to_tab_stops() {
        let entry = LogEntry::parse(
            "2025-10-28T12:34:56.789Z a\t\x1b[34mINFO\x1b[0m\tshutting down\t{\"server\": \"http\"}",
        )
        .unwrap();
        assert_eq!(
            plain(&entry.text.lines[0]),
            "a       INFO    shutting down   {\"server\": \"http\"}"
        );
    }

    /// Only objects and arrays have fields to lay out; nothing in them is lost
    #[test]
    fn test_json_values_are_not_mangled() {
        let shown = |message: &str| {
            let entry = LogEntry::parse(&format!("2025-10-28T12:34:56.789Z {message}")).unwrap();
            plain(&entry.text.lines[0]).trim_end().to_string()
        };
        for as_printed in ["42", "true", "\"x\"", "12345678901234567890123", "{}", "[]"] {
            assert_eq!(shown(as_printed), as_printed);
        }
        assert_eq!(
            shown(r#"{"msg":"a\nb\tc","tags":[],"args":{}}"#),
            r"msg=a\nb\tc    tags=[]   args={}"
        );
    }

    /// Keys stay in the order the app wrote them
    #[test]
    fn test_json_keeps_key_order() {
        let entry = LogEntry::parse(
            r#"2025-10-28T12:34:56.789Z {"time":"t","level":"debug","msg":"hi","args":{"z":1,"a":2}}"#,
        )
        .unwrap();
        let keys: Vec<_> = plain(&entry.text.lines[0])
            .split_whitespace()
            .map(|field| field.split('=').next().unwrap().to_string())
            .collect();
        assert_eq!(keys, ["time", "level", "msg", "args.z", "args.a"]);
    }

    /// A timestamp that isn't Docker's (here an event from hours earlier) stays
    #[test]
    fn test_unrelated_timestamp_is_kept() {
        let entry =
            LogEntry::parse("2025-10-28T12:34:56.789Z 2025-10-28T09:00:00Z job finished").unwrap();
        assert!(entry.without_own_timestamp.is_none());
        assert!(plain(&entry.format(true, false)).ends_with(" 2025-10-28T09:00:00Z job finished"));
        assert_eq!(
            plain(&entry.format(false, false)),
            "2025-10-28T09:00:00Z job finished"
        );
    }

    #[test]
    fn test_parse_log_entry_valid() {
        let log_line = "2025-10-28T12:34:56.789Z Hello world";
        let entry = LogEntry::parse(log_line).expect("Should parse valid log line");

        assert_eq!(entry.timestamp.format("%Y-%m-%d").to_string(), "2025-10-28");
        assert!(!entry.text.lines.is_empty());
    }

    #[test]
    fn test_parse_log_entry_with_multiple_spaces() {
        let log_line = "2025-10-28T12:34:56.789Z Message with   multiple spaces";
        let entry = LogEntry::parse(log_line).expect("Should parse log line with multiple spaces");

        assert!(!entry.text.lines.is_empty());
    }

    /// A stack trace's indentation is the app's, not part of the separator
    #[test]
    fn test_parse_log_entry_keeps_indentation() {
        let entry = LogEntry::parse("2025-10-28T12:34:56.789Z     at main.rs:10  \n").unwrap();
        assert_eq!(plain(&entry.text.lines[0]), "    at main.rs:10");
    }

    #[test]
    fn test_parse_log_entry_invalid_timestamp() {
        let log_line = "invalid-timestamp Message";
        let entry = LogEntry::parse(log_line);

        assert!(entry.is_none(), "Should return None for invalid timestamp");
    }

    #[test]
    fn test_parse_log_entry_no_space() {
        let log_line = "2025-10-28T12:34:56.789Z";
        let entry = LogEntry::parse(log_line);

        assert!(
            entry.is_none(),
            "Should return None when no space separator"
        );
    }

    #[test]
    fn test_parse_log_entry_empty_message() {
        let log_line = "2025-10-28T12:34:56.789Z ";
        let entry = LogEntry::parse(log_line).expect("Should parse log line with empty message");

        // Should parse successfully even with empty message (just check it exists)
        assert_eq!(entry.timestamp.format("%Y-%m-%d").to_string(), "2025-10-28");
    }

    #[test]
    fn test_parse_log_entry_with_json() {
        let log_line = r#"2025-10-28T12:34:56.789Z {"level":"info","message":"test log","timestamp":1234567890}"#;
        let entry = LogEntry::parse(log_line).expect("Should parse log line with JSON");

        assert_eq!(entry.timestamp.format("%Y-%m-%d").to_string(), "2025-10-28");
        // The text should be formatted as a single line (compact JSON)
        assert_eq!(
            entry.text.lines.len(),
            1,
            "JSON should be formatted on a single line"
        );
    }

    #[test]
    fn test_restyle_colors_loaded_json_lines_again() {
        // Only makes entries keep their JSON, so it can't disturb other tests
        theme::set_log_colors_can_change(true);
        let json = LogEntry::parse(r#"2025-10-28T12:34:56.789Z {"level":"info"}"#).unwrap();
        let plain = LogEntry::parse("2025-10-28T12:34:56.789Z plain").unwrap();

        let mut state = crate::core::types::LogState::new(
            ContainerKey::new("local".to_string(), "abc".to_string()),
            None,
        );
        state.log_entries = vec![json.clone(), plain.clone()];
        // Stands in for lines styled with another theme's colors
        state.log_entries[0].text = Text::raw("old colors");
        state.restyle();

        assert_eq!(state.log_entries[0].text, json.text);
        assert_eq!(state.log_entries[1].text, plain.text);
        assert_eq!(state.formatted_lines[0], json.format(true, false));
    }

    #[test]
    fn test_parse_log_entry_with_invalid_json() {
        let log_line = r#"2025-10-28T12:34:56.789Z {"invalid": json}"#;
        let entry = LogEntry::parse(log_line).expect("Should parse log line with invalid JSON");

        assert_eq!(entry.timestamp.format("%Y-%m-%d").to_string(), "2025-10-28");
        // Invalid JSON should be treated as plain text
        assert!(!entry.text.lines.is_empty());
    }

    #[test]
    fn test_parse_log_entry_with_nested_json() {
        let log_line = r#"2025-10-28T12:34:56.789Z {"user":{"name":"test","id":123},"action":"login","success":true}"#;
        let entry = LogEntry::parse(log_line).expect("Should parse log line with nested JSON");

        assert_eq!(entry.timestamp.format("%Y-%m-%d").to_string(), "2025-10-28");
        assert!(!entry.text.lines.is_empty());
    }

    #[test]
    fn test_json_formatting_flattened() {
        let log_line = r#"2025-10-28T12:34:56.789Z {"key":"value","another":"test"}"#;
        let entry = LogEntry::parse(log_line).expect("Should parse log line with JSON");

        // Convert the text to a plain string to check the flattened format
        let text_str = entry
            .text
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        // The formatted JSON should be flattened: key=value  another=test
        assert!(
            text_str.contains("another=test"),
            "JSON should be flattened with key=value format. Got: '{text_str}'"
        );
        assert!(
            text_str.contains("key=value"),
            "JSON should be flattened with key=value format. Got: '{text_str}'"
        );
        // Check that fields are separated (should contain both keys)
        assert!(
            text_str.contains("another") && text_str.contains("key"),
            "JSON should contain all fields. Got: '{text_str}'"
        );
    }

    #[test]
    fn test_json_formatting_nested() {
        let log_line = r#"2025-10-28T12:34:56.789Z {"name":"Alice","age":30,"address":{"city":"Portland","zip":"97201"}}"#;
        let entry = LogEntry::parse(log_line).expect("Should parse log line with nested JSON");

        // Convert the text to a plain string
        let text_str = entry
            .text
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        // Check for flattened nested keys using dot notation
        assert!(
            text_str.contains("name=Alice"),
            "Should contain flattened name field. Got: '{text_str}'"
        );
        assert!(
            text_str.contains("age=30"),
            "Should contain flattened age field. Got: '{text_str}'"
        );
        assert!(
            text_str.contains("address.city=Portland"),
            "Should contain flattened nested city field with dot notation. Got: '{text_str}'"
        );
        assert!(
            text_str.contains("address.zip=97201"),
            "Should contain flattened nested zip field with dot notation. Got: '{text_str}'"
        );
    }
}
