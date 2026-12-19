use gpui::{rgb, Hsla};

/// Supported character encodings for incoming serial / network / RTT byte streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8 = 0,
    Gbk = 1,
    Latin1 = 2,
}

impl TextEncoding {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Gbk,
            2 => Self::Latin1,
            _ => Self::Utf8,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Gbk => "GBK",
            Self::Latin1 => "Latin-1",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Utf8 => Self::Gbk,
            Self::Gbk => Self::Latin1,
            Self::Latin1 => Self::Utf8,
        }
    }

    pub fn decode_bytes(self, data: &[u8]) -> String {
        match self {
            Self::Utf8 => String::from_utf8_lossy(data).into_owned(),
            Self::Gbk => encoding_rs::GBK.decode(data).0.into_owned(),
            Self::Latin1 => data.iter().map(|&b| char::from(b)).collect(),
        }
    }
}

/// Stateful multi-byte text stream decoder supporting UTF-8 (2..=4B), GBK (2B), and Latin-1 (1B)
/// without corrupting characters split across OS `read()` / TCP / RTT chunk boundaries.
#[derive(Debug, Clone)]
pub struct StreamTextDecoder {
    carry: Vec<u8>,
    last_encoding: TextEncoding,
}

impl Default for StreamTextDecoder {
    fn default() -> Self {
        Self {
            carry: Vec::new(),
            last_encoding: TextEncoding::Utf8,
        }
    }
}

impl StreamTextDecoder {
    pub fn clear(&mut self) {
        self.carry.clear();
    }

    pub fn decode_chunk(&mut self, data: &[u8], enc: TextEncoding) -> String {
        if enc != self.last_encoding {
            self.carry.clear();
            self.last_encoding = enc;
        }
        if data.is_empty() {
            return String::new();
        }
        let combined: Vec<u8>;
        let bytes: &[u8] = if self.carry.is_empty() {
            data
        } else {
            combined = [self.carry.as_slice(), data].concat();
            self.carry.clear();
            &combined
        };

        match enc {
            TextEncoding::Latin1 => bytes.iter().map(|&b| char::from(b)).collect(),
            TextEncoding::Utf8 => {
                let mut decoded = String::with_capacity(bytes.len());
                let mut idx = 0usize;
                while idx < bytes.len() {
                    match std::str::from_utf8(&bytes[idx..]) {
                        Ok(valid) => {
                            decoded.push_str(valid);
                            break;
                        }
                        Err(e) => {
                            let vlen = e.valid_up_to();
                            if vlen > 0 {
                                if let Ok(s) = std::str::from_utf8(&bytes[idx..idx + vlen]) {
                                    decoded.push_str(s);
                                }
                            }
                            idx += vlen;
                            if let Some(elen) = e.error_len() {
                                decoded.push('\u{FFFD}');
                                idx += elen;
                            } else {
                                self.carry.extend_from_slice(&bytes[idx..]);
                                break;
                            }
                        }
                    }
                }
                decoded
            }
            TextEncoding::Gbk => {
                // Walk byte stream to locate any trailing lone GBK lead byte (0x81..=0xFE)
                let mut idx = 0usize;
                while idx < bytes.len() {
                    let b = bytes[idx];
                    if (0x81..=0xFE).contains(&b) {
                        if idx + 1 < bytes.len() {
                            idx += 2;
                        } else {
                            // Trailing lone GBK lead byte at end of chunk: carry to next read()
                            self.carry.push(b);
                            break;
                        }
                    } else {
                        idx += 1;
                    }
                }
                if idx == 0 {
                    String::new()
                } else {
                    encoding_rs::GBK.decode(&bytes[..idx]).0.into_owned()
                }
            }
        }
    }
}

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

fn sgr_color_themed(code: u8, bright: bool, is_dark: bool) -> Hsla {
    let hex = if is_dark {
        match (code, bright) {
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
        }
    } else {
        match (code, bright) {
            (0, false) => 0x0f172a, // black
            (1, false) => 0xb91c1c, // dark red (WCAG AA on light)
            (2, false) => 0x15803d, // dark green
            (3, false) => 0xa16207, // amber/ochre for light bg
            (4, false) => 0x1d4ed8, // dark blue
            (5, false) => 0xa21caf, // dark magenta
            (6, false) => 0x0e7490, // dark cyan
            (7, false) => 0x334155, // slate for white text on light bg
            (0, true) => 0x475569,  // gray
            (1, true) => 0xdc2626,  // red
            (2, true) => 0x16a34a,  // green
            (3, true) => 0xb45309,  // bright yellow -> readable dark amber
            (4, true) => 0x2563eb,  // blue
            (5, true) => 0xc026d3,  // magenta
            (6, true) => 0x0891b2,  // cyan
            _ => 0x1e293b,          // bright white -> readable dark slate
        }
    };
    rgb(hex).into()
}

/// Strip all ANSI CSI/OSC/ESC sequences and return clean plain text for copy/export.
pub fn strip_ansi(input: &str) -> String {
    parse_ansi_spans(input)
        .into_iter()
        .map(|s| s.text)
        .collect::<Vec<_>>()
        .join("")
}

/// Parse a single line containing ANSI CSI/OSC escape sequences into styled spans (dark palette).
/// Non-SGR CSI, OSC, and 2-byte ESC sequences are cleanly stripped.
pub fn parse_ansi_spans(input: &str) -> Vec<AnsiSpan> {
    parse_ansi_spans_themed(input, true)
}

/// Theme-aware ANSI parser: adapts standard 16-color SGR palette for dark vs light backgrounds.
pub fn parse_ansi_spans_themed(input: &str, is_dark: bool) -> Vec<AnsiSpan> {
    let bytes = input.as_bytes();
    let mut spans: Vec<AnsiSpan> = Vec::new();
    let mut style = AnsiStyle::default();
    let mut buf = String::new();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == 0x1B {
            if i + 1 >= bytes.len() {
                break;
            }
            if bytes[i + 1] == b'[' {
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
                        apply_sgr_params(params_str, &mut style, is_dark);
                    }
                }
                continue;
            } else if bytes[i + 1] == b']' {
                i += 2;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
                continue;
            } else if matches!(bytes[i + 1], b'(' | b')' | b'*' | b'+') && i + 2 < bytes.len() {
                i += 3;
                continue;
            } else {
                i += 2;
                continue;
            }
        }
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

fn xterm_256_color(idx: u8, is_dark: bool) -> Hsla {
    match idx {
        0..=7 => sgr_color_themed(idx, false, is_dark),
        8..=15 => sgr_color_themed(idx - 8, true, is_dark),
        16..=231 => {
            let n = idx - 16;
            let r = n / 36;
            let g = (n % 36) / 6;
            let b = n % 6;
            let to_u8 = |c: u8| if c == 0 { 0u32 } else { 55 + (c as u32) * 40 };
            let hex = (to_u8(r) << 16) | (to_u8(g) << 8) | to_u8(b);
            rgb(hex).into()
        }
        232..=255 => {
            let gray = 8u32 + ((idx - 232) as u32) * 10;
            let hex = (gray << 16) | (gray << 8) | gray;
            rgb(hex).into()
        }
    }
}

fn apply_sgr_params(params: &str, style: &mut AnsiStyle, is_dark: bool) {
    if params.is_empty() {
        *style = AnsiStyle::default();
        return;
    }
    let codes: Vec<u16> = params
        .split(';')
        .map(|part| part.trim().parse().unwrap_or(0))
        .collect();
    let mut i = 0usize;
    while i < codes.len() {
        let code = codes[i];
        match code {
            0 => *style = AnsiStyle::default(),
            1 => style.bold = true,
            2 => style.dim = true,
            22 => {
                style.bold = false;
                style.dim = false;
            }
            30..=37 => style.fg = Some(sgr_color_themed((code - 30) as u8, style.bold, is_dark)),
            38 => {
                if i + 2 < codes.len() && codes[i + 1] == 5 {
                    style.fg = Some(xterm_256_color((codes[i + 2] & 0xFF) as u8, is_dark));
                    i += 2;
                } else if i + 4 < codes.len() && codes[i + 1] == 2 {
                    let r = (codes[i + 2] & 0xFF) as u32;
                    let g = (codes[i + 3] & 0xFF) as u32;
                    let b = (codes[i + 4] & 0xFF) as u32;
                    style.fg = Some(rgb((r << 16) | (g << 8) | b).into());
                    i += 4;
                }
            }
            39 => style.fg = None,
            40..=47 => style.bg = Some(sgr_color_themed((code - 40) as u8, false, is_dark)),
            48 => {
                if i + 2 < codes.len() && codes[i + 1] == 5 {
                    style.bg = Some(xterm_256_color((codes[i + 2] & 0xFF) as u8, is_dark));
                    i += 2;
                } else if i + 4 < codes.len() && codes[i + 1] == 2 {
                    let r = (codes[i + 2] & 0xFF) as u32;
                    let g = (codes[i + 3] & 0xFF) as u32;
                    let b = (codes[i + 4] & 0xFF) as u32;
                    style.bg = Some(rgb((r << 16) | (g << 8) | b).into());
                    i += 4;
                }
            }
            49 => style.bg = None,
            90..=97 => style.fg = Some(sgr_color_themed((code - 90) as u8, true, is_dark)),
            100..=107 => style.bg = Some(sgr_color_themed((code - 100) as u8, true, is_dark)),
            _ => {}
        }
        i += 1;
    }
}

/// Lightweight VT100/Linux TTY line buffer that handles:
/// - `\n` new line
/// - `\r` carriage return (overwrite current line in-place for progress bars)
/// - `\x08` / `\x7f` backspace
/// - `\x1b[2J` clear screen
/// - full 32KB+ chunks without truncation
/// - stateful UTF-8, GBK, and Latin-1 multi-byte decoding across chunk boundaries
pub struct TtyScreenBuffer {
    pub lines: Vec<String>,
    max_lines: usize,
    cursor_at_line_start: bool,
    decoder: StreamTextDecoder,
    esc_carry: String,
}

impl TtyScreenBuffer {
    pub fn new(max_lines: usize) -> Self {
        Self {
            lines: vec![String::new()],
            max_lines: max_lines.max(64),
            cursor_at_line_start: false,
            decoder: StreamTextDecoder::default(),
            esc_carry: String::new(),
        }
    }

    pub fn clear(&mut self) {
        self.lines.clear();
        self.lines.push(String::new());
        self.cursor_at_line_start = false;
        self.decoder.clear();
        self.esc_carry.clear();
    }

    pub fn feed_bytes(&mut self, data: &[u8]) {
        self.feed_bytes_with_encoding(data, TextEncoding::Utf8);
    }

    pub fn feed_bytes_with_encoding(&mut self, data: &[u8], enc: TextEncoding) {
        let decoded = self.decoder.decode_chunk(data, enc);
        if !decoded.is_empty() {
            self.feed_str(&decoded);
        }
    }

    pub fn feed_str(&mut self, incoming: &str) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        let owned;
        let text: &str = if self.esc_carry.is_empty() {
            incoming
        } else {
            owned = format!("{}{}", self.esc_carry, incoming);
            self.esc_carry.clear();
            &owned
        };
        let bytes = text.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == 0x1B {
                if i + 1 >= bytes.len() {
                    self.esc_carry.push('\x1b');
                    break;
                }
                if bytes[i + 1] == b'[' {
                    let seq_start = i;
                    let mut j = i + 2;
                    while j < bytes.len() && !(0x40..=0x7E).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j >= bytes.len() {
                        if bytes.len() - seq_start <= 64 {
                            self.esc_carry.push_str(&text[seq_start..]);
                            break;
                        }
                        i += 2;
                        continue;
                    }
                    let cmd = bytes[j];
                    let params = std::str::from_utf8(&bytes[seq_start + 2..j]).unwrap_or("");
                    i = j + 1;
                    match cmd {
                        b'J' if params == "2" || params == "3" => {
                            self.clear();
                        }
                        b'K' => {
                            if params == "2"
                                || (params.is_empty() || params == "0") && self.cursor_at_line_start
                            {
                                if let Some(cur) = self.lines.last_mut() {
                                    cur.clear();
                                }
                                self.cursor_at_line_start = false;
                            }
                        }
                        b'H' | b'f' => {
                            if params.is_empty() || params == "1;1" || params == "0;0" {
                                self.cursor_at_line_start = true;
                            }
                        }
                        b'm' => {
                            if self.cursor_at_line_start {
                                if let Some(cur) = self.lines.last_mut() {
                                    cur.clear();
                                }
                                self.cursor_at_line_start = false;
                            }
                            if let Some(cur) = self.lines.last_mut() {
                                cur.push_str(&text[seq_start..i]);
                            }
                        }
                        _ => {}
                    }
                    continue;
                } else if bytes[i + 1] == b']' {
                    let seq_start = i;
                    let mut j = i + 2;
                    let mut found_end = None;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            found_end = Some(j + 1);
                            break;
                        }
                        if bytes[j] == 0x1B && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            found_end = Some(j + 2);
                            break;
                        }
                        j += 1;
                    }
                    if let Some(end_idx) = found_end {
                        i = end_idx;
                        continue;
                    }
                    if bytes.len() - seq_start <= 256 {
                        self.esc_carry.push_str(&text[seq_start..]);
                        break;
                    }
                    i += 2;
                    continue;
                }
            }

            let Some(ch) = text[i..].chars().next() else {
                i += 1;
                continue;
            };
            i += ch.len_utf8();

            match ch {
                '\x0c' => {
                    self.clear();
                }
                '\r' => {
                    if bytes.get(i) == Some(&b'\n') {
                        i += 1;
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
                        let mut trailing_sgr = String::new();
                        while cur.ends_with('m') {
                            if let Some(esc_pos) = cur.rfind("\x1b[") {
                                let seq = &cur[esc_pos..];
                                if seq
                                    .bytes()
                                    .skip(2)
                                    .take(seq.len().saturating_sub(3))
                                    .all(|b| b.is_ascii_digit() || b == b';')
                                {
                                    trailing_sgr.insert_str(0, seq);
                                    cur.truncate(esc_pos);
                                    continue;
                                }
                            }
                            break;
                        }
                        cur.pop();
                        cur.push_str(&trailing_sgr);
                    }
                }
                '\x07' => {}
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

        tty.feed_str("old\n\x1b[2J\x1b[Hprompt# ");
        assert_eq!(tty.lines.len(), 1);
        assert_eq!(tty.lines[0], "prompt# ");
    }

    #[test]
    fn parses_256_color_and_truecolor_sgr_without_corrupting_style() {
        let line = "\x1b[38;5;196;1mHOT\x1b[0m \x1b[38;2;0;128;255mBLUE\x1b[48;2;10;20;30mBG\x1b[0m";
        let spans = parse_ansi_spans(line);
        assert_eq!(spans.len(), 4);
        assert_eq!(spans[0].text, "HOT");
        assert!(spans[0].fg.is_some() && spans[0].bold);
        assert_eq!(spans[1].text, " ");
        assert!(spans[1].fg.is_none());
        assert_eq!(spans[2].text, "BLUE");
        assert!(spans[2].fg.is_some());
        assert_eq!(spans[3].text, "BG");
        assert!(spans[3].fg.is_some() && spans[3].bg.is_some());
    }

    #[test]
    fn tty_buffer_reconstructs_split_csi_osc_and_utf8_across_chunks() {
        let mut tty = TtyScreenBuffer::new(100);
        let zh = "中文".as_bytes();
        tty.feed_bytes(&zh[..2]);
        tty.feed_bytes(&zh[2..]);
        tty.feed_bytes(b"\x1b]0;MCU Console\x07");
        tty.feed_bytes(b"\x1b[3");
        tty.feed_bytes(b"2mOK\x1b[0m");
        assert_eq!(tty.lines.len(), 1);
        assert_eq!(strip_ansi(&tty.lines[0]), "中文OK");
        assert!(tty.lines[0].contains("\x1b[32m"));
    }

    #[test]
    fn tty_buffer_decodes_split_gbk_and_large_32kb_chunks_without_truncation() {
        let mut tty = TtyScreenBuffer::new(500);
        // "中文" in GBK is [0xD6, 0xD0, 0xCE, 0xC4] — split right between 0xD6 and 0xD0
        let gbk = [0xD6u8, 0xD0, 0xCE, 0xC4];
        tty.feed_bytes_with_encoding(&gbk[..1], TextEncoding::Gbk);
        tty.feed_bytes_with_encoding(&gbk[1..3], TextEncoding::Gbk);
        tty.feed_bytes_with_encoding(&gbk[3..], TextEncoding::Gbk);
        assert_eq!(strip_ansi(&tty.lines[0]), "中文");

        // Feed >16KB (100 lines x 180B = 18000B) in a single chunk: must NOT truncate at 4096B
        tty.clear();
        let mut big = Vec::new();
        for idx in 0..100 {
            big.extend_from_slice(format!("LINE_{:03}_{}\n", idx, "X".repeat(165)).as_bytes());
        }
        assert!(big.len() > 16_384);
        tty.feed_bytes_with_encoding(&big, TextEncoding::Utf8);
        assert!(tty.lines.iter().any(|l| l.starts_with("LINE_099_")));
    }

    #[test]
    fn parse_ansi_strips_osc_and_adapts_light_palette() {
        let raw = "\x1b]0;WindowTitle\x07\x1b[33mWARN\x1b[0m\x1b7ok";
        let dark = parse_ansi_spans_themed(raw, true);
        let light = parse_ansi_spans_themed(raw, false);
        assert_eq!(strip_ansi(raw), "WARNok");
        assert_eq!(dark[0].text, "WARN");
        assert_ne!(dark[0].fg, light[0].fg);
    }
}
