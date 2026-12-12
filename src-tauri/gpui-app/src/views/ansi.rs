use gpui::{rgb, Hsla};

/// A styled text span parsed from ANSI SGR escape sequences.
#[derive(Debug, Clone, PartialEq)]
pub struct AnsiSpan {
    pub text: String,
    pub fg: Option<Hsla>,
    pub bg: Option<Hsla>,
    pub bold: bool,
    pub dim: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct AnsiStyle {
    fg: Option<Hsla>,
    bg: Option<Hsla>,
    bold: bool,
    dim: bool,
}

fn sgr_color(code: u8, bright: bool) -> Hsla {
    let hex = match (code, bright) {
        (0, false) => 0x1e293b, // black
        (1, false) => 0xef4444, // red
        (2, false) => 0x22c55e, // green
        (3, false) => 0xeab308, // yellow
        (4, false) => 0x3b82f6, // blue
        (5, false) => 0xd946ef, // magenta
        (6, false) => 0x06b6d4, // cyan
        (7, false) => 0xe2e8f0, // white
        (0, true) => 0x64748b,  // bright black (gray)
        (1, true) => 0xf87171,  // bright red
        (2, true) => 0x4ade80,  // bright green
        (3, true) => 0xfacc15,  // bright yellow
        (4, true) => 0x60a5fa,  // bright blue
        (5, true) => 0xe879f9,  // bright magenta
        (6, true) => 0x22d3ee,  // bright cyan
        _ => 0xffffff,          // bright white
    };
    rgb(hex).into()
}

/// Strip all ANSI CSI escape sequences and return clean plain text for copy/export.
pub fn strip_ansi(input: &str) -> String {
    parse_ansi_spans(input)
        .into_iter()
        .map(|s| s.text)
        .collect::<Vec<_>>()
        .join("")
}

/// Parse a single line containing ANSI CSI escape sequences into styled spans.
/// Non-SGR CSI sequences (e.g. `\x1b[K`, `\x1b[2J`) are cleanly stripped.
pub fn parse_ansi_spans(input: &str) -> Vec<AnsiSpan> {
    let bytes = input.as_bytes();
    let mut spans: Vec<AnsiSpan> = Vec::new();
    let mut style = AnsiStyle::default();
    let mut buf = String::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            // Flush current text segment
            if !buf.is_empty() {
                spans.push(AnsiSpan {
                    text: std::mem::take(&mut buf),
                    fg: style.fg,
                    bg: style.bg,
                    bold: style.bold,
                    dim: style.dim,
                });
            }
            i += 2;
            let param_start = i;
            while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                let cmd = bytes[i];
                let params_str = std::str::from_utf8(&bytes[param_start..i]).unwrap_or("");
                i += 1;
                if cmd == b'm' {
                    apply_sgr_params(params_str, &mut style);
                }
            }
            continue;
        }
        // Advance one UTF-8 character safely
        if let Some(ch) = input[i..].chars().next() {
            if ch != '\r' {
                buf.push(ch);
            }
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }

    if !buf.is_empty() || spans.is_empty() {
        spans.push(AnsiSpan {
            text: buf,
            fg: style.fg,
            bg: style.bg,
            bold: style.bold,
            dim: style.dim,
        });
    }
    spans
}

fn apply_sgr_params(params: &str, style: &mut AnsiStyle) {
    if params.is_empty() {
        *style = AnsiStyle::default();
        return;
    }
    for part in params.split(';') {
        let code: u16 = part.trim().parse().unwrap_or(0);
        match code {
            0 => *style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            30..=37 => style.fg = Some(sgr_color((code - 30) as u8, style.bold)),
            39 => style.fg = None,
            40..=47 => style.bg = Some(sgr_color((code - 40) as u8, false)),
            49 => style.bg = None,
            90..=97 => style.fg = Some(sgr_color((code - 90) as u8, true)),
            100..=107 => style.bg = Some(sgr_color((code - 100) as u8, true)),
            _ => {}
        }
    }
}

/// Lightweight VT100/Linux TTY line buffer that handles:
/// - `\n` new line
/// - `\r` carriage return (overwrite current line in-place for progress bars!)
/// - `\x08` / `\x7f` backspace
/// - `\x1b[2J` clear screen
/// - preserves ANSI SGR color sequences for live color rendering
pub struct TtyScreenBuffer {
    pub lines: Vec<String>,
    max_lines: usize,
    cursor_at_line_start: bool,
}

impl TtyScreenBuffer {
    pub fn new(max_lines: usize) -> Self {
        Self {
            lines: vec![String::new()],
            max_lines: max_lines.max(64),
            cursor_at_line_start: false,
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.lines.push(String::new());
        self.cursor_at_line_start = false;
    }

    pub fn feed_bytes(&mut self, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        self.feed_str(&text);
    }

    pub fn feed_str(&mut self, text: &str) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        // Handle clear screen ESC[2J
        if text.contains("\x1b[2J") || text.contains('\x0c') {
            self.clear();
        }
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\x0c' => {
                    self.clear();
                }
                '\r' => {
                    // If followed by \n, treat \r\n as newline; otherwise overwrite current line (progress bar)
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                        self.push_newline();
                    } else {
                        self.cursor_at_line_start = true;
                    }
                }
                '\n' => {
                    self.push_newline();
                }
                '\x08' | '\x7f' => {
                    if let Some(cur) = self.lines.last_mut() {
                        cur.pop();
                    }
                }
                '\x07' => {} // Bell ignored
                other => {
                    if self.cursor_at_line_start {
                        if let Some(cur) = self.lines.last_mut() {
                            cur.clear();
                        }
                        self.cursor_at_line_start = false;
                    }
                    if let Some(cur) = self.lines.last_mut() {
                        if cur.len() >= 2048 {
                            self.push_newline();
                        }
                        if let Some(cur2) = self.lines.last_mut() {
                            cur2.push(other);
                        }
                    }
                }
            }
        }
    }

    fn push_newline(&mut self) {
        self.cursor_at_line_start = false;
        self.lines.push(String::new());
        if self.lines.len() > self.max_lines {
            let drain = self.lines.len() - self.max_lines;
            self.lines.drain(0..drain);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ansi_sgr_colors_and_strips_control_codes() {
        let line = "\x1b[1;32m[INFO]\x1b[0m boot ok \x1b[31mERR\x1b[K\x1b[0m";
        let spans = parse_ansi_spans(line);
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].text, "[INFO]");
        assert!(spans[0].bold && spans[0].fg.is_some());
        assert_eq!(spans[1].text, " boot ok ");
        assert!(spans[1].fg.is_none());
        assert_eq!(spans[2].text, "ERR");
        assert!(spans[2].fg.is_some());
    }

    #[test]
    fn tty_buffer_handles_cr_progress_backspace_and_clear() {
        let mut tty = TtyScreenBuffer::new(100);
        tty.feed_str("Loading 10%\rLoading 50%\rLoading 100%\r\nabc\x7fd");
        assert_eq!(tty.lines.len(), 2);
        assert_eq!(tty.lines[0], "Loading 100%");
        assert_eq!(tty.lines[1], "abd");

        tty.feed_str("\x1b[2Jprompt# ");
        assert_eq!(tty.lines.len(), 1);
        assert!(tty.lines[0].ends_with("prompt# "));
    }
}
