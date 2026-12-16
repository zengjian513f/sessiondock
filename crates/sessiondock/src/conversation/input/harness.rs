//! Input surfaces from Kiro V3, CodeBuddy Code and Factory Droid.
//! Focus and decorations matter: native menus can retain the prompt underneath.
use crate::delivery::driver::{self, ScreenCapture};

pub(super) fn editor(source: &str, capture: &ScreenCapture) -> Option<String> {
    let raw: Vec<_> = capture.text.lines().collect();
    let rows: Vec<_> = raw.iter().map(|line| driver::strip_ansi(line)).collect();
    let cursor = usize::from(capture.cursor.1);
    match source {
        "kiro" => kiro(&rows, &raw, cursor, capture.cursor.0),
        "codebuddy" => codebuddy(&rows, &raw, cursor, capture.cursor.0),
        "droid" => droid(&rows, &raw, cursor),
        "omp" => omp(&rows, &raw, cursor, capture.cursor.0),
        _ => None,
    }
}

fn rule(row: &str) -> bool {
    let row = row.trim_end();
    row.starts_with("────────") && row.chars().all(|ch| ch == '─')
}

fn software_cursor(raw: &str) -> bool {
    driver::styled_cells(raw, |_, style| style.inverse).contains(&true)
}

fn body(rows: &[String], marker: &str) -> Option<String> {
    let (first, rest) = rows.split_first()?;
    let mut text = first.strip_prefix(marker)?.trim_end().to_string();
    for row in rest {
        text.push('\n');
        text.push_str(
            row.strip_prefix("  ")
                .or_else(|| row.is_empty().then_some(""))?
                .trim_end(),
        );
    }
    Some(text.trim_end().to_string())
}

fn kiro(rows: &[String], raw: &[&str], cursor: usize, x: u16) -> Option<String> {
    if x < 2 || !software_cursor(raw.get(cursor)?) {
        return None;
    }
    let upper = rows[..cursor].iter().rposition(|line| rule(line))?;
    let start =
        (upper + 1..=cursor).find(|&i| rows[i].starts_with("› ") || rows[i].starts_with("> "))?;
    let header = &rows[upper + 1..start];
    let marker = if rows[start].starts_with("› ") {
        if header.first()?.trim().is_empty() || !header.last()?.trim().is_empty() {
            return None;
        }
        "› "
    } else {
        if !header.first()?.trim().starts_with("kiro · ") {
            return None;
        }
        "> "
    };
    let last = rows
        .iter()
        .rposition(|row| !row.trim().is_empty())?
        .max(cursor);
    let text = body(&rows[start..=last], marker)?;
    if cursor == start && x == 2 {
        // The native hint is painted after the inverse blank cell. Typing the
        // identical sentence, then moving Home, leaves its glyphs unstyled.
        let cells = driver::styled_cells(&raw[start..=last].join("\n"), |ch, s| (ch, s.foreground));
        let hint_style = cells
            .iter()
            .skip(2)
            .filter(|(ch, _)| !ch.is_whitespace())
            .all(|(_, colored)| *colored);
        let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let hint = folded
            .strip_suffix(" /sessions to resume · /copy to clipboard")
            .or_else(|| folded.strip_suffix(" /copy to clipboard"))
            .unwrap_or(&folded);
        if hint_style
            && (hint == "ask a question or describe a task ↵"
                || hint.starts_with("Kiro is working · ")
                    && (hint.ends_with("Ctrl+S to queue") || hint.ends_with("Ctrl+S to steer")))
        {
            return Some(String::new());
        }
    }
    Some(text)
}

fn codebuddy(rows: &[String], raw: &[&str], cursor: usize, x: u16) -> Option<String> {
    if x < 2 || !software_cursor(raw.get(cursor)?) {
        return None;
    }
    let upper = rows[..cursor].iter().rposition(|line| rule(line))?;
    let lower = (cursor + 1..rows.len()).find(|&i| rule(&rows[i]))?;
    if rows[upper].trim_end() != rows[lower].trim_end() {
        return None;
    }
    // Slash completion and the '?' help sheet keep the very same boxed
    // editor, but replace the agent-navigation footer with their own rows.
    let footer = rows.get(lower + 1)?.trim();
    let (_, agents) = footer.split_once('←')?;
    let hint = agents.trim_start();
    if !(hint.starts_with("for agents")
        || hint.split_whitespace().next()?.parse::<usize>().is_ok()
            && matches!(
                hint.split_whitespace().nth(1),
                Some("agent" | "agents" | "done")
            ))
    {
        return None;
    }
    body(&rows[upper + 1..lower], "> ")
}

/// Oh My Pi (omp v19.4.11) TUI composer recognition.
/// Verified layout: status/context bar containing `π` and `──` directly above the
/// `╰─ ` (or boxed `│ ` / `❯ `) editor row, with optional dim shortcut hint on the right.
fn omp(rows: &[String], raw: &[&str], cursor: usize, x: u16) -> Option<String> {
    if cursor >= rows.len() {
        return None;
    }
    let header = rows[..cursor]
        .iter()
        .rposition(|line| line.contains('π') && line.contains("──"))?;
    let start = (header + 1..=cursor).find(|&i| {
        let trimmed = rows[i].trim_start();
        trimmed.starts_with("╰─")
            || trimmed.starts_with("❯ ")
            || trimmed.starts_with("› ")
            || trimmed.starts_with("> ")
    })?;
    let trimmed_first = rows[start].trim_start();
    let (marker, min_x) = if trimmed_first.starts_with("╰─ ") {
        ("╰─ ", 3u16)
    } else if trimmed_first.starts_with("╰─") {
        ("╰─", 2u16)
    } else if trimmed_first.starts_with("❯ ") {
        ("❯ ", 2u16)
    } else if trimmed_first.starts_with("› ") {
        ("› ", 2u16)
    } else {
        ("> ", 2u16)
    };
    if x < min_x {
        return None;
    }
    let end = rows
        .iter()
        .rposition(|row| !row.trim().is_empty())?
        .max(cursor);
    let mut lines = Vec::new();
    let first_rest = rows[start]
        .trim_start()
        .strip_prefix(marker)?
        .trim_end();
    let leading_ws = rows[start].chars().take_while(|ch| ch.is_whitespace()).count();
    let prefix_chars = leading_ws + marker.chars().count();
    let max_hint_x = u16::try_from(leading_ws)
        .unwrap_or(u16::MAX)
        .saturating_add(min_x)
        .saturating_add(2);
    // Strip right-aligned dim shortcut hints such as `⇧⇥  to change thinking effort`
    // when the cursor is at the start of an empty editor row.
    let first_clean = if cursor == start
        && x <= max_hint_x
        && first_rest.contains("to change thinking effort")
        && raw.get(start).is_some_and(|line| {
            let cells = driver::styled_cells(line, |ch, s| (ch, s.dim || s.foreground));
            let mut hint_cells = cells
                .iter()
                .skip(prefix_chars)
                .filter(|(ch, _)| !ch.is_whitespace())
                .peekable();
            hint_cells.peek().is_some() && hint_cells.all(|(_, styled)| *styled)
        }) {
        ""
    } else {
        first_rest
    };
    lines.push(first_clean.to_owned());
    for row in &rows[start + 1..=end] {
        let trimmed = row.trim();
        if trimmed.is_empty() || rule(row) {
            break;
        }
        lines.push(row.trim_start_matches('│').trim().to_owned());
    }
    Some(lines.join("\n").trim_end().to_owned())
}

fn droid_footer(row: &str) -> bool {
    let row = row.trim();
    let left = row.split_once("  ").map_or(row, |(left, _)| left);
    let hint = left
        .strip_prefix("[⏱ ")
        .and_then(|timer| timer.split_once("] "))
        .map_or(left, |(_, hint)| hint);
    matches!(
        hint,
        "? for help"
            | "? 查看帮助"
            | "? per chiedere aiuto"
            | "? でヘルプを表示"
            | "? 를 눌러 도움말 표시"
    ) || row.ends_with("  IDE ◌")
}

fn droid(rows: &[String], raw: &[&str], cursor: usize) -> Option<String> {
    // Droid parks the hardware cursor below the interface. Its focused
    // chatInput paints a single inverse cell inside the input area.
    let last = rows.iter().rposition(|row| !row.trim().is_empty())?;
    if cursor <= last {
        return None;
    }
    let footer = rows[..=last].iter().rposition(|row| droid_footer(row))?;
    let boundary = footer.checked_sub(1)?;
    let boxed = rows[boundary].starts_with("╰─") && rows[boundary].trim_end().ends_with("─╯");
    let start = if boxed {
        rows[..boundary]
            .iter()
            .rposition(|row| row.starts_with("╭─") && row.trim_end().ends_with("─╮"))?
            + 1
    } else {
        // WSL uses a left margin and a blank line in place of the frame.
        if !rows[boundary].trim().is_empty() {
            return None;
        }
        rows[..boundary]
            .iter()
            .rposition(|row| row.starts_with(" > "))?
    };
    let mut text = String::new();
    let mut cursor_seen = false;
    let mut placeholder = false;
    let mut all_hint = true;
    for i in start..boundary {
        let cells = driver::styled_cells(raw[i], |ch, style| (ch, style));
        let prefix = match (boxed, i == start) {
            (true, true) => "│ > ",
            (true, false) => "│   ",
            (false, true) => " > ",
            (false, false) => "   ",
        };
        if !rows[i].starts_with(prefix) {
            return None;
        }
        let content = cells.get(prefix.chars().count()..)?;
        let content = if boxed {
            let (right, inner) = content.split_last()?;
            if right.0 != '│' {
                return None;
            }
            inner
        } else {
            content
        };
        for (col, (ch, style)) in content.iter().enumerate() {
            if style.inverse {
                if cursor_seen {
                    return None;
                }
                cursor_seen = true;
            }
            if !ch.is_whitespace() {
                if i == start && col == 0 && style.inverse {
                    placeholder = true;
                } else if !style.dim {
                    all_hint = false;
                }
            }
        }
        let line = content.iter().map(|(ch, _)| ch).collect::<String>();
        text.push_str(line.trim_end());
        text.push('\n');
    }
    if !cursor_seen {
        return None;
    }
    // A one-character draft with the cursor on its first character is real
    // text. A native placeholder also has a dim remainder.
    if placeholder && all_hint && text.chars().filter(|ch| !ch.is_whitespace()).count() > 1 {
        return Some(String::new());
    }
    Some(text.trim_end().to_string())
}
