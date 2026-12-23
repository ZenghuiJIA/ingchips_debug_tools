use super::common::{parse_hex_u32_strict, section_header, workspace_context_tags};
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{
    canvas, div, fill, point, prelude::*, px, rgb, size, App, Bounds, Context, Entity, Hsla,
    Subscription, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    select::{Select, SelectEvent, SelectState},
    tag::Tag,
    v_flex, ActiveTheme as _, Disableable as _, IconName, IndexPath, Sizable as _,
};
use hil_desktop_core::{checksum::crc32_ieee, is_swd_paused_error, DesktopBackend};
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

const LCD_RES_PRESETS: [(u16, u16); 6] = [
    (128, 64),
    (128, 128),
    (160, 80),
    (240, 240),
    (240, 320),
    (320, 240),
];

const REFRESH_INTERVALS_MS: [u64; 3] = [1000, 500, 200];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb565Le,
    Rgb565Be,
    Argb8888Le,
    Mono1Bit,
}

impl PixelFormat {
    const ALL: [Self; 4] = [
        Self::Rgb565Le,
        Self::Rgb565Be,
        Self::Argb8888Le,
        Self::Mono1Bit,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Rgb565Le => "RGB565 (LE)",
            Self::Rgb565Be => "RGB565 (BE/SPI)",
            Self::Argb8888Le => "ARGB8888 (32b)",
            Self::Mono1Bit => "Mono 1-bit",
        }
    }

    fn total_bytes(self, w: usize, h: usize) -> usize {
        match self {
            Self::Rgb565Le | Self::Rgb565Be => w.saturating_mul(h).saturating_mul(2),
            Self::Argb8888Le => w.saturating_mul(h).saturating_mul(4),
            Self::Mono1Bit => ((h + 7) / 8).saturating_mul(w).max((w * h + 7) / 8),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonoAddressingMode {
    HorizontalLinear,
    Ssd1306PageVertical,
}

impl MonoAddressingMode {
    fn label(self) -> &'static str {
        match self {
            Self::HorizontalLinear => "水平线性 1-bit",
            Self::Ssd1306PageVertical => "SSD1306 页式纵向",
        }
    }

    fn toggle(self) -> Self {
        match self {
            Self::HorizontalLinear => Self::Ssd1306PageVertical,
            Self::Ssd1306PageVertical => Self::HorizontalLinear,
        }
    }
}

pub fn parse_resolution_wh(raw: &str) -> Result<(u16, u16), String> {
    let s = raw.trim();
    let parts: Vec<&str> = s
        .split(|c: char| matches!(c, 'x' | 'X' | '×' | '*' | ',' | ' '))
        .filter(|p| !p.is_empty())
        .collect();
    if parts.len() != 2 {
        return Err(format!("分辨率格式应为 WxH (如 240x135)，当前: `{}`", raw));
    }
    let w = parts[0]
        .parse::<u16>()
        .map_err(|_| format!("非法宽度: `{}`", parts[0]))?;
    let h = parts[1]
        .parse::<u16>()
        .map_err(|_| format!("非法高度: `{}`", parts[1]))?;
    if !(8..=800).contains(&w) || !(8..=800).contains(&h) {
        return Err("分辨率宽高需在 8..=800 像素范围内".into());
    }
    Ok((w, h))
}

pub fn decode_framebuffer_rgba8(
    raw: &[u8],
    w: usize,
    h: usize,
    fmt: PixelFormat,
    mono_mode: MonoAddressingMode,
) -> Vec<u8> {
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let dst = (y * w + x) * 4;
            let (r, g, b) = match fmt {
                PixelFormat::Rgb565Le | PixelFormat::Rgb565Be => {
                    let bo = (y * w + x) * 2;
                    if bo + 2 <= raw.len() {
                        let val = if fmt == PixelFormat::Rgb565Le {
                            u16::from_le_bytes([raw[bo], raw[bo + 1]])
                        } else {
                            u16::from_be_bytes([raw[bo], raw[bo + 1]])
                        };
                        let red = ((((val >> 11) & 0x1F) as u32) * 255 / 31) as u8;
                        let grn = ((((val >> 5) & 0x3F) as u32) * 255 / 63) as u8;
                        let blu = (((val & 0x1F) as u32) * 255 / 31) as u8;
                        (red, grn, blu)
                    } else {
                        (15, 23, 42)
                    }
                }
                PixelFormat::Argb8888Le => {
                    let bo = (y * w + x) * 4;
                    if bo + 4 <= raw.len() {
                        (raw[bo + 2], raw[bo + 1], raw[bo])
                    } else {
                        (15, 23, 42)
                    }
                }
                PixelFormat::Mono1Bit => {
                    let on = match mono_mode {
                        MonoAddressingMode::HorizontalLinear => {
                            let bit_idx = y * w + x;
                            let byte = raw.get(bit_idx / 8).copied().unwrap_or(0);
                            ((byte >> (bit_idx % 8)) & 1) != 0
                        }
                        MonoAddressingMode::Ssd1306PageVertical => {
                            let page = y / 8;
                            let bit = y % 8;
                            let byte = raw.get(page * w + x).copied().unwrap_or(0);
                            ((byte >> bit) & 1) != 0
                        }
                    };
                    if on {
                        (248, 250, 252)
                    } else {
                        (15, 23, 42)
                    }
                }
            };
            out[dst] = r;
            out[dst + 1] = g;
            out[dst + 2] = b;
            out[dst + 3] = 255;
        }
    }
    out
}

/// Pure-Rust RFC 2083 RGBA8 PNG encoder (stored Deflate blocks + Adler32 + IEEE CRC32).
pub fn encode_rgba8_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "PNG 尺寸溢出".to_string())?;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err(format!(
            "RGBA 缓冲区长度不匹配: 期望 {} B，实际 {} B",
            expected,
            rgba.len()
        ));
    }

    let write_chunk = |buf: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]| {
        buf.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        let crc_start = buf.len();
        buf.extend_from_slice(tag);
        buf.extend_from_slice(payload);
        let crc = crc32_ieee(&buf[crc_start..]);
        buf.extend_from_slice(&crc.to_be_bytes());
    };

    let row_bytes = (width as usize) * 4;
    let mut raw_scanlines = Vec::with_capacity((row_bytes + 1) * (height as usize));
    for y in 0..(height as usize) {
        raw_scanlines.push(0u8); // Filter type 0 (None)
        let start = y * row_bytes;
        raw_scanlines.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    // Zlib header (CMF=0x78, FLG=0x01) + uncompressed Deflate stored blocks + Adler-32
    let mut zlib = Vec::with_capacity(raw_scanlines.len() + (raw_scanlines.len() / 65535 + 2) * 5 + 6);
    zlib.extend_from_slice(&[0x78, 0x01]);
    let chunks: Vec<&[u8]> = if raw_scanlines.is_empty() {
        vec![&[]]
    } else {
        raw_scanlines.chunks(65_535).collect()
    };
    for (idx, blk) in chunks.iter().enumerate() {
        let is_last = idx + 1 == chunks.len();
        zlib.push(if is_last { 0x01 } else { 0x00 });
        let len = blk.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(blk);
    }
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &b in &raw_scanlines {
        s1 = (s1 + b as u32) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    let adler = (s2 << 16) | s1;
    zlib.extend_from_slice(&adler.to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // 8-bit depth
    ihdr[9] = 6; // RGBA8
    ihdr[10] = 0;
    ihdr[11] = 0;
    ihdr[12] = 0;
    write_chunk(&mut png, b"IHDR", &ihdr);
    write_chunk(&mut png, b"IDAT", &zlib);
    write_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

pub struct LcdScreenMirrorView {
    backend: DesktopBackend,
    res_idx: usize,
    res_w: u16,
    res_h: u16,
    format_idx: usize,
    mono_mode: MonoAddressingMode,
    fb_addr_input: Entity<InputState>,
    res_input: Entity<InputState>,
    fb_addr: u32,
    rgba_frame: Arc<Vec<u8>>,
    frame_w: usize,
    frame_h: usize,
    has_real_capture: bool,
    is_capturing: bool,
    continuous: bool,
    continuous_gen: u64,
    fps_idx: usize,
    res_select: Entity<SelectState<Vec<String>>>,
    format_select: Entity<SelectState<Vec<String>>>,
    fps_select: Entity<SelectState<Vec<String>>>,
    paused_notice: Option<String>,
    last_stats: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl LcdScreenMirrorView {
    pub fn new(backend: DesktopBackend, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let fb_addr_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("显存地址如 0x20004000");
            st.set_value("0x20004000", window, cx);
            st
        });
        let res_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("自定义 WxH 如 240x135");
            st.set_value("240x240", window, cx);
            st
        });
        let res_items: Vec<String> = LCD_RES_PRESETS
            .iter()
            .map(|(w, h)| format!("{}×{}", w, h))
            .collect();
        let res_select = cx.new(|cx| {
            SelectState::new(res_items, Some(IndexPath::default().row(3)), window, cx)
        });
        let fmt_items: Vec<String> = PixelFormat::ALL
            .iter()
            .map(|f| f.label().to_string())
            .collect();
        let format_select = cx.new(|cx| {
            SelectState::new(fmt_items, Some(IndexPath::default().row(0)), window, cx)
        });
        let fps_items: Vec<String> = vec!["1 Hz".into(), "2 Hz".into(), "5 Hz".into()];
        let fps_select = cx.new(|cx| {
            SelectState::new(fps_items, Some(IndexPath::default().row(1)), window, cx)
        });

        let res_sub = cx.subscribe_in(
            &res_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, window, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = LCD_RES_PRESETS
                        .iter()
                        .position(|(w, h)| format!("{}×{}", w, h) == chosen.as_str())
                    {
                        this.res_idx = pos;
                        let (w, h) = LCD_RES_PRESETS[pos];
                        this.res_w = w;
                        this.res_h = h;
                        this.res_input.update(cx, |st, cx| {
                            st.set_value(format!("{}x{}", w, h), window, cx);
                        });
                        if !this.has_real_capture {
                            this.generate_test_pattern();
                        }
                        cx.notify();
                    }
                }
            },
        );
        let fmt_sub = cx.subscribe_in(
            &format_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    if let Some(pos) = PixelFormat::ALL
                        .iter()
                        .position(|f| f.label() == chosen.as_str())
                    {
                        this.format_idx = pos;
                        cx.notify();
                    }
                }
            },
        );
        let fps_sub = cx.subscribe_in(
            &fps_select,
            window,
            |this, _, ev: &SelectEvent<Vec<String>>, _, cx| {
                if let SelectEvent::Confirm(Some(chosen)) = ev {
                    this.fps_idx = match chosen.as_str() {
                        "1 Hz" => 0,
                        "5 Hz" => 2,
                        _ => 1,
                    };
                    cx.notify();
                }
            },
        );

        let (rw, rh) = LCD_RES_PRESETS[3];
        let mut this = Self {
            backend,
            res_idx: 3,
            res_w: rw,
            res_h: rh,
            format_idx: 0,
            mono_mode: MonoAddressingMode::Ssd1306PageVertical,
            fb_addr_input,
            res_input,
            fb_addr: 0x2000_4000,
            rgba_frame: Arc::new(Vec::new()),
            frame_w: rw as usize,
            frame_h: rh as usize,
            has_real_capture: false,
            is_capturing: false,
            continuous: false,
            continuous_gen: 0,
            fps_idx: 1,
            res_select,
            format_select,
            fps_select,
            paused_notice: None,
            last_stats: None,
            _subscriptions: vec![res_sub, fmt_sub, fps_sub],
        };
        this.generate_test_pattern();
        this
    }

    fn generate_test_pattern(&mut self) {
        let bars: [[u8; 3]; 8] = [
            [255, 255, 255],
            [250, 204, 21],
            [6, 182, 212],
            [16, 185, 129],
            [217, 70, 239],
            [244, 63, 94],
            [59, 130, 246],
            [24, 24, 27],
        ];
        let w = self.res_w.max(8) as usize;
        let h = self.res_h.max(8) as usize;
        let mut rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let dst = (y * w + x) * 4;
                let rgb_px = if y < (h * 3) / 4 {
                    bars[(x * 8) / w]
                } else {
                    let shade = ((x * 255) / w.max(1)) as u8;
                    [shade, shade, shade]
                };
                rgba[dst] = rgb_px[0];
                rgba[dst + 1] = rgb_px[1];
                rgba[dst + 2] = rgb_px[2];
                rgba[dst + 3] = 255;
            }
        }
        self.frame_w = w;
        self.frame_h = h;
        self.rgba_frame = Arc::new(rgba);
        self.has_real_capture = false;
        self.paused_notice = None;
    }

    fn sync_inputs(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let raw_addr = self.fb_addr_input.read(cx).value().trim().to_string();
        let addr = parse_hex_u32_strict(&raw_addr)?;
        let raw_res = self.res_input.read(cx).value().trim().to_string();
        if !raw_res.is_empty() {
            let (w, h) = parse_resolution_wh(&raw_res)?;
            self.res_w = w;
            self.res_h = h;
        }
        self.fb_addr = addr;
        Ok(())
    }

    fn capture_once(&mut self, quiet_toast: bool, cx: &mut Context<Self>) {
        if self.is_capturing {
            return;
        }
        if let Err(e) = self.sync_inputs(cx) {
            self.backend.notify_error(e);
            return;
        }
        self.is_capturing = true;
        cx.notify();

        let addr = self.fb_addr;
        let res_w = self.res_w as usize;
        let res_h = self.res_h as usize;
        let fmt = PixelFormat::ALL[self.format_idx % PixelFormat::ALL.len()];
        let mono_mode = self.mono_mode;
        let total_bytes = fmt.total_bytes(res_w, res_h);
        let backend = self.backend.clone();
        let probe_id = self.backend.workspace.selected_probe_id();
        let swd_khz = self.backend.workspace.swd_clock_khz();

        cx.spawn(async move |view, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let t0 = Instant::now();
                    let mut raw = Vec::with_capacity(total_bytes);
                    let mut off = 0usize;
                    let mut backend_used = "PyOCD";
                    while off < total_bytes {
                        let chunk_n = (total_bytes - off).min(4096);
                        let cur_addr = addr
                            .checked_add(off as u32)
                            .ok_or_else(|| "显存读取地址溢出 32 位边界".to_string())?;
                        let r = backend.debug_probe.read_memory_for_probe(
                            cur_addr,
                            chunk_n,
                            swd_khz,
                            probe_id.as_deref(),
                        )?;
                        backend_used = r.backend_used;
                        raw.extend_from_slice(&r.bytes);
                        off += chunk_n;
                    }
                    let rgba = decode_framebuffer_rgba8(&raw, res_w, res_h, fmt, mono_mode);
                    Ok::<(Vec<u8>, usize, f32, &'static str), String>((
                        rgba,
                        raw.len(),
                        t0.elapsed().as_secs_f32() * 1000.0,
                        backend_used,
                    ))
                })
                .await;

            let _ = view.update(cx, |v, cx| {
                v.is_capturing = false;
                match res {
                    Ok((rgba, nbytes, ms, used)) => {
                        v.frame_w = res_w;
                        v.frame_h = res_h;
                        v.rgba_frame = Arc::new(rgba);
                        v.has_real_capture = true;
                        v.paused_notice = None;
                        let summary = format!(
                            "{}×{} 原生分辨率 · {} B · {:.1} ms ({})",
                            res_w, res_h, nbytes, ms, used
                        );
                        v.last_stats = Some(summary.clone());
                        if !quiet_toast {
                            v.backend.notify_success(format!("显存抓帧完成: {}", summary));
                        }
                    }
                    Err(e) if is_swd_paused_error(&e) => {
                        v.paused_notice = Some("独占 SWD 操作挂起中，完成后自动恢复镜像…".into());
                    }
                    Err(e) => {
                        v.paused_notice = None;
                        if v.continuous {
                            v.continuous = false;
                        }
                        v.backend.notify_warn(format!("显存抓帧失败: {}", e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_continuous(&mut self, cx: &mut Context<Self>) {
        if self.continuous {
            self.continuous = false;
            self.continuous_gen = self.continuous_gen.wrapping_add(1);
            self.paused_notice = None;
            cx.notify();
            return;
        }
        if let Err(e) = self.sync_inputs(cx) {
            self.backend.notify_error(e);
            return;
        }
        self.continuous = true;
        self.continuous_gen = self.continuous_gen.wrapping_add(1);
        let gen = self.continuous_gen;
        cx.notify();

        cx.spawn(async move |view, cx| {
            loop {
                let mut wait_ms = 500u64;
                let keep_going = view
                    .update(cx, |v, cx| {
                        if !v.continuous || v.continuous_gen != gen {
                            return false;
                        }
                        wait_ms = REFRESH_INTERVALS_MS[v.fps_idx % REFRESH_INTERVALS_MS.len()];
                        if v.backend.debug_probe.is_live_watch_paused() {
                            v.paused_notice =
                                Some("独占 SWD 操作挂起中，完成后自动恢复镜像…".into());
                            cx.notify();
                        } else if !v.is_capturing {
                            v.capture_once(true, cx);
                        }
                        true
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(wait_ms))
                    .await;
            }
        })
        .detach();
    }

    fn export_png(&mut self, cx: &mut Context<Self>) {
        let w = self.frame_w as u32;
        let h = self.frame_h as u32;
        let rgba = Arc::clone(&self.rgba_frame);
        let default_name = format!("lcd_0x{:08X}_{}x{}.png", self.fb_addr, w, h);
        let backend = self.backend.clone();
        cx.spawn(async move |_view, cx| {
            let res = crate::file_dialog::spawn_sta_blocking(cx, move || {
                let picked = rfd::FileDialog::new()
                    .set_file_name(&default_name)
                    .add_filter("PNG Image", &["png"])
                    .save_file();
                let Some(path) = picked else {
                    return Ok(None);
                };
                let bytes = encode_rgba8_png(w, h, &rgba)?;
                fs::write(&path, &bytes).map_err(|e| format!("写入 PNG 失败: {}", e))?;
                Ok::<Option<(String, usize)>, String>(Some((
                    path.display().to_string(),
                    bytes.len(),
                )))
            })
            .await
            .unwrap_or(Ok(None));
            match res {
                Ok(Some((p, sz))) => {
                    backend.notify_success(format!("已导出原生分辨率 PNG ({} B): {}", sz, p));
                }
                Ok(None) => {}
                Err(e) => backend.notify_error(e),
            }
        })
        .detach();
    }

    #[cfg(test)]
    pub fn test_exercise_formats_and_decode(&mut self, cx: &mut Context<Self>) -> usize {
        assert_eq!(parse_resolution_wh("240x135"), Ok((240, 135)));
        self.mono_mode = self.mono_mode.toggle();
        let w = 16usize;
        let h = 8usize;
        let mut last_png_len = 0usize;
        for (idx, fmt) in PixelFormat::ALL.iter().enumerate() {
            self.format_idx = idx;
            let raw = vec![0x5Au8; fmt.total_bytes(w, h)];
            let rgba = decode_framebuffer_rgba8(&raw, w, h, *fmt, self.mono_mode);
            assert_eq!(rgba.len(), w * h * 4);
            let png = encode_rgba8_png(w as u32, h as u32, &rgba).expect("encode png");
            assert!(png.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));
            last_png_len = png.len();
            self.rgba_frame = Arc::new(rgba);
            self.frame_w = w;
            self.frame_h = h;
            self.has_real_capture = true;
            self.last_stats = Some(format!("{} {}x{}", fmt.label(), w, h));
        }
        cx.notify();
        last_png_len
    }
}

impl Render for LcdScreenMirrorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_dark = cx.theme().mode.is_dark();
        let sem = SemanticColors::for_theme(is_dark);
        let theme = cx.theme();
        let cyan: Hsla = sem.info;
        let fmt = PixelFormat::ALL[self.format_idx % PixelFormat::ALL.len()];
        let rgba = Arc::clone(&self.rgba_frame);
        let fw = self.frame_w.max(1);
        let fh = self.frame_h.max(1);

        v_flex()
            .size_full()
            .bg(theme.background)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .child(section_header(
                        IconName::Frame,
                        cyan,
                        "LCD Framebuffer 实时镜像",
                        "原生分辨率 SWD 显存读取 · RGB565/ARGB8888/SSD1306 页式寻址 · 一键导出 PNG",
                        theme.background,
                        theme.border,
                        theme.muted_foreground,
                    ))
                    .child(workspace_context_tags(&self.backend)),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .p_2p5()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .child(div().w(rem_px(138.)).child(Input::new(&self.fb_addr_input).xsmall()))
                    .child(div().w(rem_px(108.)).child(Input::new(&self.res_input).xsmall()))
                    .child(
                        div()
                            .w(rem_px(94.))
                            .child(Select::new(&self.res_select).xsmall()),
                    )
                    .child(
                        div()
                            .w(rem_px(116.))
                            .child(Select::new(&self.format_select).xsmall()),
                    )
                    .when(fmt == PixelFormat::Mono1Bit, |this| {
                        this.child(
                            Button::new("lcd-mono-mode")
                                .xsmall()
                                .label(self.mono_mode.label())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.mono_mode = this.mono_mode.toggle();
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .w(rem_px(76.))
                            .child(Select::new(&self.fps_select).xsmall()),
                    )
                    .child(
                        Button::new("lcd-continuous")
                            .xsmall()
                            .when(self.continuous, |b| b.danger())
                            .label(if self.continuous { "停止连续" } else { "连续镜像" })
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_continuous(cx))),
                    )
                    .child(
                        Button::new("lcd-cap")
                            .xsmall()
                            .primary()
                            .disabled(self.is_capturing)
                            .label(if self.is_capturing { "抓帧中..." } else { "单次抓帧" })
                            .on_click(cx.listener(|this, _, _, cx| this.capture_once(false, cx))),
                    )
                    .child(
                        Button::new("lcd-export-png")
                            .xsmall()
                            .icon(IconName::ArrowDown)
                            .label("导出 PNG")
                            .on_click(cx.listener(|this, _, _, cx| this.export_png(cx))),
                    )
                    .child(
                        Button::new("lcd-test")
                            .xsmall()
                            .ghost()
                            .label("彩条测试")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.generate_test_pattern();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_3()
                    .gap_2()
                    .rounded_xl()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.secondary)
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .flex_1()
                            .w_full()
                            .min_h(rem_px(200.))
                            .child(
                                canvas(
                                    move |_bounds, _window, _cx| {},
                                    move |bounds, _, window, _cx: &mut App| {
                                        if rgba.len() < fw * fh * 4 {
                                            return;
                                        }
                                        let avail_w = f32::from(bounds.size.width).max(16.0);
                                        let avail_h = f32::from(bounds.size.height).max(16.0);
                                        let scale = (avail_w / fw as f32)
                                            .min(avail_h / fh as f32)
                                            .clamp(0.5, 8.0);
                                        let draw_w = fw as f32 * scale;
                                        let draw_h = fh as f32 * scale;
                                        let ox = bounds.origin.x + px((avail_w - draw_w) * 0.5);
                                        let oy = bounds.origin.y + px((avail_h - draw_h) * 0.5);

                                        // Compress horizontal runs of identical RGB pixels per scanline
                                        // so full native 320x240 renders sharply at 60 FPS with zero 64x48 downsampling!
                                        for y in 0..fh {
                                            let row_y0 = oy + px(y as f32 * scale);
                                            let row_y1 = oy + px((y + 1) as f32 * scale);
                                            let row_h = (row_y1 - row_y0).max(px(1.0));
                                            let mut x = 0usize;
                                            while x < fw {
                                                let base = (y * fw + x) * 4;
                                                let r0 = rgba[base];
                                                let g0 = rgba[base + 1];
                                                let b0 = rgba[base + 2];
                                                let mut run_end = x + 1;
                                                while run_end < fw {
                                                    let nb = (y * fw + run_end) * 4;
                                                    if rgba[nb] == r0
                                                        && rgba[nb + 1] == g0
                                                        && rgba[nb + 2] == b0
                                                    {
                                                        run_end += 1;
                                                    } else {
                                                        break;
                                                    }
                                                }
                                                let x0 = ox + px(x as f32 * scale);
                                                let x1 = ox + px(run_end as f32 * scale);
                                                let packed = ((r0 as u32) << 16)
                                                    | ((g0 as u32) << 8)
                                                    | (b0 as u32);
                                                let quad_bounds = Bounds::new(
                                                    point(x0, row_y0),
                                                    size((x1 - x0).max(px(1.0)), row_h),
                                                );
                                                window.paint_quad(fill(quad_bounds, rgb(packed)));
                                                x = run_end;
                                            }
                                        }
                                    },
                                )
                                .size_full(),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(if self.has_real_capture {
                                Tag::success().xsmall().child("SWD LIVE")
                            } else {
                                Tag::warning().xsmall().child("TEST PATTERN (未抓帧)")
                            })
                            .when_some(self.paused_notice.clone(), |this, note| {
                                this.child(Tag::warning().xsmall().child(note))
                            })
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .text_size(rem_px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(format!(
                                        "FB @ 0x{:08X} · {} × {} · {}{}",
                                        self.fb_addr,
                                        fw,
                                        fh,
                                        fmt.label(),
                                        self.last_stats
                                            .as_deref()
                                            .map(|s| format!(" · {}", s))
                                            .unwrap_or_default()
                                    )),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssd1306_page_addressing_and_png_export_are_exact() {
        // 8x8 OLED single page: column 0 has bit 0 (top) and bit 7 (bottom) set -> 0x81
        let mut raw = [0u8; 8];
        raw[0] = 0x81;
        let rgba = decode_framebuffer_rgba8(
            &raw,
            8,
            8,
            PixelFormat::Mono1Bit,
            MonoAddressingMode::Ssd1306PageVertical,
        );
        assert_eq!(rgba[0], 248); // (x=0, y=0) ON
        assert_eq!(rgba[4], 15); // (x=1, y=0) OFF
        assert_eq!(rgba[(7 * 8) * 4], 248); // (x=0, y=7) ON

        let png = encode_rgba8_png(8, 8, &rgba).expect("valid PNG");
        assert_eq!(&png[0..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes([png[16], png[17], png[18], png[19]]), 8);
        assert_eq!(u32::from_be_bytes([png[20], png[21], png[22], png[23]]), 8);
    }
}
