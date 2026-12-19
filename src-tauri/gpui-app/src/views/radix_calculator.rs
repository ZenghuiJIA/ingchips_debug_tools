use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use crate::typography::rem_px;
use gpui::{div, prelude::*, ClipboardItem, Context, Entity, Hsla, Subscription, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    tag::Tag,
    v_flex, ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
};
use hil_desktop_core::checksum::{
    checksum8, crc16_ccitt, crc16_modbus, crc32_ieee, parse_hex_bytes, xor8,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadixInputMode {
    AutoPrefix,
    Hex,
    Dec,
    Bin,
}

impl RadixInputMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::AutoPrefix => "进制: 自动(0x/0b)",
            Self::Hex => "进制: 强制 HEX",
            Self::Dec => "进制: 强制 DEC",
            Self::Bin => "进制: 强制 BIN",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::AutoPrefix => Self::Hex,
            Self::Hex => Self::Dec,
            Self::Dec => Self::Bin,
            Self::Bin => Self::AutoPrefix,
        }
    }
}

pub struct RadixCalculatorView {
    pub value: u64,
    is_64bit: bool,
    input_mode: RadixInputMode,
    slice_msb: u32,
    slice_lsb: u32,
    ambiguous_hex_candidate: Option<u64>,
    parse_basis_label: String,
    value_input: Entity<InputState>,
    float_input: Entity<InputState>,
    hex_payload_input: Entity<InputState>,
    crc_summary: String,
    last_crc_values: Option<(u8, u8, u16, u16, u32)>,
    copy_notice: Option<String>,
    _subscriptions: Vec<Subscription>,
}

/// Parse flexible 32/64-bit integer with explicit radix disambiguation so unprefixed 8-digit
/// numbers like `20004000` never silently masquerade as hex without alerting the user.
fn parse_u64_disambiguated(
    raw: &str,
    mode: RadixInputMode,
    mask: u64,
) -> Result<(u64, &'static str, Option<u64>), String> {
    let s = raw.trim().replace('_', "");
    if s.is_empty() {
        return Err("请输入数值".into());
    }
    match mode {
        RadixInputMode::Hex => {
            let clean = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(&s);
            let v = u64::from_str_radix(clean, 16)
                .map_err(|_| format!("无法按十六进制解析 `{}`", raw))?;
            Ok((v & mask, "HEX", None))
        }
        RadixInputMode::Bin => {
            let clean = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")).unwrap_or(&s);
            let v = u64::from_str_radix(clean, 2)
                .map_err(|_| format!("无法按二进制解析 `{}`", raw))?;
            Ok((v & mask, "BIN", None))
        }
        RadixInputMode::Dec => {
            if s.starts_with('-') {
                let iv = s
                    .parse::<i64>()
                    .map_err(|_| format!("无法按有符号十进制解析 `{}`", raw))?;
                Ok(((iv as u64) & mask, "DEC(有符号)", None))
            } else {
                let uv = s
                    .parse::<u64>()
                    .map_err(|_| format!("无法按无符号十进制解析 `{}`", raw))?;
                Ok((uv & mask, "DEC", None))
            }
        }
        RadixInputMode::AutoPrefix => {
            if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                let v = u64::from_str_radix(hex, 16)
                    .map_err(|_| format!("非法 0x 十六进制 `{}`", raw))?;
                Ok((v & mask, "HEX(0x)", None))
            } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
                let v = u64::from_str_radix(bin, 2)
                    .map_err(|_| format!("非法 0b 二进制 `{}`", raw))?;
                Ok((v & mask, "BIN(0b)", None))
            } else if let Some(oct) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) {
                let v = u64::from_str_radix(oct, 8)
                    .map_err(|_| format!("非法 0o 八进制 `{}`", raw))?;
                Ok((v & mask, "OCT(0o)", None))
            } else if s.starts_with('-') {
                let iv = s
                    .parse::<i64>()
                    .map_err(|_| format!("非法负整数 `{}`", raw))?;
                Ok(((iv as u64) & mask, "DEC(有符号)", None))
            } else if s.chars().all(|c| c.is_ascii_digit()) {
                let dec_v = s
                    .parse::<u64>()
                    .map_err(|_| format!("十进制超出 64-bit 范围 `{}`", raw))?;
                // Detect address-like unprefixed digit strings (e.g. `20004000` or `08000000`)
                let alt_hex = if s.len() == 8 || s.len() == 16 || s.starts_with('0') {
                    u64::from_str_radix(&s, 16).ok().map(|h| h & mask)
                } else {
                    None
                };
                Ok((dec_v & mask, "DEC(纯数字)", alt_hex.filter(|&h| h != (dec_v & mask))))
            } else {
                let hex_v = u64::from_str_radix(&s, 16)
                    .map_err(|_| format!("无法解析 `{}`（请加 0x / 0b 前缀或切换输入进制）", raw))?;
                Ok((hex_v & mask, "HEX(含A-F)", None))
            }
        }
    }
}

impl RadixCalculatorView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let value_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("0x20004FB0")
                .placeholder("输入整数 (0x20004FB0 / 115200 / 0b1010 / -1)")
        });
        let float_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("IEEE-754 浮点反查 (如 3.1415926 或 -0.0005)")
        });
        let hex_payload_input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value("01 03 00 00 00 02")
                .placeholder("输入 HEX 字节流计算校验 (清空则不填假数据)")
        });

        let sub1 = cx.subscribe_in(&value_input, window, |this, input, ev: &InputEvent, _window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Change) {
                let raw = input.read(cx).value().to_string();
                if raw.trim().is_empty() {
                    this.ambiguous_hex_candidate = None;
                    return;
                }
                this.apply_raw_value(&raw, matches!(ev, InputEvent::PressEnter { .. }));
                cx.notify();
            }
        });
        let sub_f = cx.subscribe_in(&float_input, window, |this, input, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let raw = input.read(cx).value().to_string();
                this.apply_float_reverse(&raw, window, cx);
            }
        });
        let sub2 = cx.subscribe_in(
            &hex_payload_input,
            window,
            |this, input, ev: &InputEvent, _window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Change) {
                    let txt = input.read(cx).value().to_string();
                    this.recompute_crc(txt.trim());
                    cx.notify();
                }
            },
        );

        let mut this = Self {
            value: 0x2000_4FB0,
            is_64bit: false,
            input_mode: RadixInputMode::AutoPrefix,
            slice_msb: 15,
            slice_lsb: 8,
            ambiguous_hex_candidate: None,
            parse_basis_label: "HEX(0x)".into(),
            value_input,
            float_input,
            hex_payload_input,
            crc_summary: String::new(),
            last_crc_values: None,
            copy_notice: None,
            _subscriptions: vec![sub1, sub_f, sub2],
        };
        this.recompute_crc("01 03 00 00 00 02");
        this
    }

    fn active_mask(&self) -> u64 {
        if self.is_64bit {
            u64::MAX
        } else {
            u32::MAX as u64
        }
    }

    fn max_bit(&self) -> u32 {
        if self.is_64bit { 63 } else { 31 }
    }

    fn apply_raw_value(&mut self, raw: &str, verbose_notice: bool) {
        match parse_u64_disambiguated(raw, self.input_mode, self.active_mask()) {
            Ok((v, basis, alt_hex)) => {
                self.value = v;
                self.parse_basis_label = basis.into();
                self.ambiguous_hex_candidate = alt_hex;
                if verbose_notice {
                    self.copy_notice = Some(if self.is_64bit {
                        format!("已按 {} 应用 0x{:016X}", basis, v)
                    } else {
                        format!("已按 {} 应用 0x{:08X}", basis, v as u32)
                    });
                }
            }
            Err(e) => {
                if verbose_notice {
                    self.copy_notice = Some(format!("无法解析: {}", e));
                }
            }
        }
    }

    fn apply_float_reverse(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.copy_notice = Some("请输入浮点数后再反查机器码".into());
            cx.notify();
            return;
        }
        if self.is_64bit {
            match trimmed.parse::<f64>() {
                Ok(f) => {
                    self.value = f.to_bits();
                    self.parse_basis_label = "IEEE-754 F64".into();
                    self.ambiguous_hex_candidate = None;
                    self.sync_input_hex(window, cx);
                    self.copy_notice = Some(format!("F64 {} → 0x{:016X}", f, self.value));
                }
                Err(_) => self.copy_notice = Some(format!("非法 F64 浮点数: {}", raw)),
            }
        } else {
            match trimmed.parse::<f32>() {
                Ok(f) => {
                    self.value = f.to_bits() as u64;
                    self.parse_basis_label = "IEEE-754 F32".into();
                    self.ambiguous_hex_candidate = None;
                    self.sync_input_hex(window, cx);
                    self.copy_notice = Some(format!("F32 {} → 0x{:08X}", f, self.value as u32));
                }
                Err(_) => self.copy_notice = Some(format!("非法 F32 浮点数: {}", raw)),
            }
        }
        cx.notify();
    }

    pub fn toggle_bit(&mut self, bit: u32) {
        if bit <= self.max_bit() {
            self.value = (self.value ^ (1u64 << bit)) & self.active_mask();
            self.ambiguous_hex_candidate = None;
        }
    }

    fn sync_input_hex(&self, window: &mut Window, cx: &mut Context<Self>) {
        let hex = if self.is_64bit {
            format!("0x{:016X}", self.value)
        } else {
            format!("0x{:08X}", self.value as u32)
        };
        self.value_input
            .update(cx, |inp, cx| inp.set_value(hex, window, cx));
    }

    pub fn recompute_crc(&mut self, input: &str) {
        if input.trim().is_empty() {
            self.last_crc_values = None;
            self.crc_summary = "请输入至少 1 字节 HEX 数据（已清空，绝不填充假示例）".into();
            return;
        }
        match parse_hex_bytes(input) {
            Ok(bytes) if !bytes.is_empty() => {
                let s8 = checksum8(&bytes);
                let x8 = xor8(&bytes);
                let m16 = crc16_modbus(&bytes);
                let c16 = crc16_ccitt(&bytes);
                let c32 = crc32_ieee(&bytes);
                self.last_crc_values = Some((s8, x8, m16, c16, c32));
                self.crc_summary = format!(
                    "Bytes={} | SUM8=0x{:02X} | XOR8=0x{:02X} | CRC16-Modbus=0x{:04X} | CRC16-CCITT=0x{:04X} | CRC32=0x{:08X}",
                    bytes.len(),
                    s8,
                    x8,
                    m16,
                    c16,
                    c32
                );
            }
            Ok(_) => {
                self.last_crc_values = None;
                self.crc_summary = "请输入至少 1 字节 HEX 数据".into();
            }
            Err(e) => {
                self.last_crc_values = None;
                self.crc_summary = format!("解析错误: {}", e);
            }
        }
    }

    fn extract_bit_slice(&self) -> (u32, u32, u32, u64, i64) {
        let hi = self.slice_msb.min(self.max_bit()).max(self.slice_lsb.min(self.max_bit()));
        let lo = self.slice_lsb.min(self.max_bit()).min(hi);
        let width = hi - lo + 1;
        let mask = if width >= 64 {
            u64::MAX
        } else {
            (1u64 << width) - 1
        };
        let unsigned_val = (self.value >> lo) & mask;
        let signed_val = if width >= 64 {
            unsigned_val as i64
        } else if (unsigned_val & (1u64 << (width - 1))) != 0 {
            (unsigned_val | !mask) as i64
        } else {
            unsigned_val as i64
        };
        (hi, lo, width, unsigned_val, signed_val)
    }
}

impl Render for RadixCalculatorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let accent = theme.primary;
        let mono = theme.mono_font_family.clone();

        let (hex_str, dec_display, dec_copy, oct_str, float_title, float_str) = if self.is_64bit {
            let u = self.value;
            let s = u as i64;
            let f = f64::from_bits(u);
            (
                format!("0x{:016X}", u),
                format!("{} / {}", u, s),
                format!("{}", u),
                format!("0o{:o}", u),
                "IEEE-754 Float64",
                format!("{:.8e}", f),
            )
        } else {
            let u = self.value as u32;
            let s = u as i32;
            let f = f32::from_bits(u);
            (
                format!("0x{:08X}", u),
                format!("{} / {}", u, s),
                format!("{}", u),
                format!("0o{:o}", u),
                "IEEE-754 Float32",
                format!("{:.6e}", f),
            )
        };

        let (s_hi, s_lo, s_width, s_uval, s_ival) = self.extract_bit_slice();
        let slice_hex = format!("0x{:X}", s_uval);
        let slice_summary = format!(
            "[{}:{}] ({} bits) = {} (DEC: {} / 有符号: {})",
            s_hi, s_lo, s_width, slice_hex, s_uval, s_ival
        );

        v_flex()
            .id("radix-calc-scroll")
            .size_full()
            .overflow_y_scroll()
            .bg(bg)
            .p_4()
            .gap_3()
            // Header + Bit-Width Switch + Bitwise Ops
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_base()
                                    .font_semibold()
                                    .child(loc_text(
                                        "嵌入式程序员进制转换 · IEEE-754 · 位段与校验计算器",
                                        "嵌入式程式員進位轉換 · IEEE-754 · 位段與校驗計算器",
                                        "Embedded Radix, IEEE-754, Bitfield & Checksum Calculator",
                                    )),
                            )
                            .child(Tag::info().xsmall().child(format!(
                                "{} · 解析源: {}",
                                if self.is_64bit { "64-bit" } else { "32-bit" },
                                self.parse_basis_label
                            )))
                            .when_some(self.copy_notice.clone(), |this, note| {
                                if note.contains("无法解析") || note.contains("非法") || note.contains("错误") {
                                    this.child(Tag::danger().xsmall().child(note))
                                } else {
                                    this.child(Tag::success().xsmall().child(note))
                                }
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .child({
                                let b = Button::new("calc-width-tog")
                                    .xsmall()
                                    .label(if self.is_64bit { "位宽: 64-bit" } else { "位宽: 32-bit" })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.is_64bit = !this.is_64bit;
                                        this.value &= this.active_mask();
                                        this.slice_msb = this.slice_msb.min(this.max_bit());
                                        this.slice_lsb = this.slice_lsb.min(this.slice_msb);
                                        this.sync_input_hex(window, cx);
                                        cx.notify();
                                    }));
                                if self.is_64bit { b.primary() } else { b }
                            })
                            .child(Button::new("calc-shl").xsmall().label("<< 1").on_click(cx.listener(|this, _, window, cx| {
                                this.value = this.value.wrapping_shl(1) & this.active_mask();
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-shr").xsmall().label(">> 1").on_click(cx.listener(|this, _, window, cx| {
                                this.value = (this.value & this.active_mask()).wrapping_shr(1);
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-not").xsmall().label("NOT (~)").on_click(cx.listener(|this, _, window, cx| {
                                this.value = (!this.value) & this.active_mask();
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-swap").xsmall().label("Swap Endian").on_click(cx.listener(|this, _, window, cx| {
                                this.value = if this.is_64bit {
                                    this.value.swap_bytes()
                                } else {
                                    (this.value as u32).swap_bytes() as u64
                                };
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-clr").xsmall().danger().label("CLR").on_click(cx.listener(|this, _, window, cx| {
                                this.value = 0;
                                this.ambiguous_hex_candidate = None;
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            }))),
                    ),
            )
            // Row 1: Direct Integer Input + Explicit Radix Selector + Disambiguation Prompt
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .flex_wrap()
                            .child(
                                Button::new("calc-radix-mode")
                                    .small()
                                    .label(self.input_mode.label())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.input_mode = this.input_mode.next();
                                        let raw = this.value_input.read(cx).value().to_string();
                                        if !raw.trim().is_empty() {
                                            this.apply_raw_value(&raw, true);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(div().flex_1().min_w(rem_px(220.)).child(Input::new(&self.value_input).small()))
                            .child(
                                Button::new("calc-apply")
                                    .small()
                                    .primary()
                                    .label("应用整数")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let raw = this.value_input.read(cx).value().to_string();
                                        this.apply_raw_value(&raw, true);
                                        cx.notify();
                                    })),
                            )
                            .child(div().w(rem_px(210.)).child(Input::new(&self.float_input).small()))
                            .child(
                                Button::new("calc-float-rev")
                                    .small()
                                    .label("浮点→机器码")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let raw = this.float_input.read(cx).value().to_string();
                                        this.apply_float_reverse(&raw, window, cx);
                                    })),
                            )
                            .child(Button::new("pre-ing-flash").xsmall().ghost().label("0x02000000").on_click(cx.listener(|this, _, window, cx| {
                                this.value = 0x0200_0000;
                                this.ambiguous_hex_candidate = None;
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("pre-sram").xsmall().ghost().label("0x20000000").on_click(cx.listener(|this, _, window, cx| {
                                this.value = 0x2000_0000;
                                this.ambiguous_hex_candidate = None;
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("pre-periph").xsmall().ghost().label("0x40001000").on_click(cx.listener(|this, _, window, cx| {
                                this.value = 0x4000_1000;
                                this.ambiguous_hex_candidate = None;
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            }))),
                    )
                    .when_some(self.ambiguous_hex_candidate, |this, hex_alt| {
                        this.child(
                            h_flex()
                                .px_3()
                                .py_1()
                                .gap_2()
                                .items_center()
                                .rounded_md()
                                .border_1()
                                .border_color(sem.warning.opacity(0.55))
                                .bg(sem.warning.opacity(0.10))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(sem.warning)
                                        .child(format!(
                                            "提示：无 0x 前缀纯数字当前已按十进制解析；若您输入的是十六进制地址，可一键切换为 0x{:08X}",
                                            hex_alt
                                        )),
                                )
                                .child(
                                    Button::new("calc-use-hex-alt")
                                        .xsmall()
                                        .primary()
                                        .label(format!("按 HEX 0x{:08X} 应用", hex_alt))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.value = hex_alt & this.active_mask();
                                            this.parse_basis_label = "HEX(显式确认)".into();
                                            this.ambiguous_hex_candidate = None;
                                            this.sync_input_hex(window, cx);
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            // Synchronized representations with 1-click copy
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(radix_card("copy-hex", "HEX", hex_str.clone(), hex_str, sem.success, card_bg, border, muted_fg, mono.clone(), cx))
                    .child(radix_card(
                        "copy-dec",
                        if self.is_64bit { "DEC (u64 / i64)" } else { "DEC (u32 / i32)" },
                        dec_display,
                        dec_copy,
                        sem.info,
                        card_bg,
                        border,
                        muted_fg,
                        mono.clone(),
                        cx,
                    ))
                    .child(radix_card("copy-oct", "OCT", oct_str.clone(), oct_str, sem.warning, card_bg, border, muted_fg, mono.clone(), cx))
                    .child(radix_card("copy-flt", float_title, float_str.clone(), float_str, sem.purple, card_bg, border, muted_fg, mono.clone(), cx)),
            )
            // Interactive Bit Toggle Grid + Bitfield Slice Extractor `[msb:lsb]`
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(muted_fg)
                                    .child(if self.is_64bit {
                                        "64-Bit 寄存器位操作矩阵（左键翻转位 · Shift+左键设为 MSB · 右键设为 LSB）"
                                    } else {
                                        "32-Bit 寄存器位操作矩阵（左键翻转位 · Shift+左键设为 MSB · 右键设为 LSB）"
                                    }),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .flex_wrap()
                                    .child(Button::new("msb-dn").xsmall().ghost().label("MSB-").on_click(cx.listener(|this, _, _, cx| {
                                        this.slice_msb = this.slice_msb.saturating_sub(1).max(this.slice_lsb);
                                        cx.notify();
                                    })))
                                    .child(Button::new("msb-up").xsmall().ghost().label("MSB+").on_click(cx.listener(|this, _, _, cx| {
                                        this.slice_msb = (this.slice_msb + 1).min(this.max_bit());
                                        cx.notify();
                                    })))
                                    .child(Button::new("lsb-dn").xsmall().ghost().label("LSB-").on_click(cx.listener(|this, _, _, cx| {
                                        this.slice_lsb = this.slice_lsb.saturating_sub(1);
                                        cx.notify();
                                    })))
                                    .child(Button::new("lsb-up").xsmall().ghost().label("LSB+").on_click(cx.listener(|this, _, _, cx| {
                                        this.slice_lsb = (this.slice_lsb + 1).min(this.slice_msb);
                                        cx.notify();
                                    })))
                                    .child(Tag::info().xsmall().child(slice_summary))
                                    .child({
                                        let copy_slice = slice_hex.clone();
                                        Button::new("copy-slice")
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Copy)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(copy_slice.clone()));
                                                this.copy_notice = Some(format!("已复制位段 {}", copy_slice));
                                                cx.notify();
                                            }))
                                    }),
                            ),
                    )
                    .when(self.is_64bit, |this| {
                        this.child(self.render_bit_row(63, 48, s_hi, s_lo, accent, sem.info, border, cx))
                            .child(self.render_bit_row(47, 32, s_hi, s_lo, accent, sem.info, border, cx))
                    })
                    .child(self.render_bit_row(31, 16, s_hi, s_lo, accent, sem.info, border, cx))
                    .child(self.render_bit_row(15, 0, s_hi, s_lo, accent, sem.info, border, cx)),
            )
            // Checksum Calculator Card
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(accent)
                                    .child("原生 Rust 查表校验计算 (SUM8 / XOR8 / CRC16-Modbus / CRC16-CCITT / CRC32)"),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .when_some(self.last_crc_values, |el, (_, _, m16, _, c32)| {
                                        let m16_le = format!("{:02X} {:02X}", m16 & 0xFF, m16 >> 8);
                                        let c32_hex = format!("0x{:08X}", c32);
                                        el.child(
                                            Button::new("copy-modbus-le")
                                                .xsmall()
                                                .ghost()
                                                .label(format!("复制 Modbus小端 ({})", m16_le))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(ClipboardItem::new_string(m16_le.clone()));
                                                    this.copy_notice = Some(format!("已复制 Modbus CRC {}", m16_le));
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Button::new("copy-crc32")
                                                .xsmall()
                                                .ghost()
                                                .label(format!("复制 CRC32 ({})", c32_hex))
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.write_to_clipboard(ClipboardItem::new_string(c32_hex.clone()));
                                                    this.copy_notice = Some(format!("已复制 CRC32 {}", c32_hex));
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .child({
                                        let summary_copy = self.crc_summary.clone();
                                        Button::new("copy-crc-all")
                                            .xsmall()
                                            .ghost()
                                            .icon(IconName::Copy)
                                            .label("复制摘要")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(summary_copy.clone()));
                                                this.copy_notice = Some("已复制校验摘要".into());
                                                cx.notify();
                                            }))
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(div().flex_1().min_w(rem_px(240.)).child(Input::new(&self.hex_payload_input).small()))
                            .child(
                                Button::new("calc-crc-btn")
                                    .small()
                                    .primary()
                                    .label("计算校验")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let txt = this.hex_payload_input.read(cx).value().to_string();
                                        this.recompute_crc(txt.trim());
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("calc-crc-sample")
                                    .small()
                                    .ghost()
                                    .label("填入示例")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.hex_payload_input.update(cx, |inp, cx| {
                                            inp.set_value("01 03 00 00 00 02", window, cx);
                                        });
                                        this.recompute_crc("01 03 00 00 00 02");
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("calc-crc-clear")
                                    .small()
                                    .ghost()
                                    .label("清空")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.hex_payload_input.update(cx, |inp, cx| {
                                            inp.set_value("", window, cx);
                                        });
                                        this.recompute_crc("");
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(Tag::secondary().small().child(self.crc_summary.clone())),
            )
    }
}

impl RadixCalculatorView {
    #[allow(clippy::too_many_arguments)]
    fn render_bit_row(
        &self,
        high: u32,
        low: u32,
        slice_hi: u32,
        slice_lo: u32,
        accent: Hsla,
        slice_accent: Hsla,
        border: Hsla,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        h_flex().gap_1().flex_wrap().children((low..=high).rev().map(|bit| {
            let is_set = ((self.value >> bit) & 1) == 1;
            let in_slice = bit >= slice_lo && bit <= slice_hi;
            let nibble_gap = bit != low && bit % 4 == 0;
            v_flex()
                .items_center()
                .gap_0p5()
                .when(nibble_gap, |this| this.mr_2())
                .child(
                    div()
                        .text_size(rem_px(10.))
                        .font_family(mono.clone())
                        .text_color(if in_slice {
                            slice_accent
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(format!("{}", bit)),
                )
                .child(
                    div()
                        .id(("bit-btn", bit as usize))
                        .w(rem_px(30.))
                        .h(rem_px(28.))
                        .rounded_sm()
                        .border_1()
                        .border_color(if is_set {
                            accent
                        } else if in_slice {
                            slice_accent.opacity(0.75)
                        } else {
                            border
                        })
                        .bg(if is_set {
                            accent.opacity(0.22)
                        } else if in_slice {
                            slice_accent.opacity(0.10)
                        } else {
                            cx.theme().background
                        })
                        .hover(|s| s.border_color(accent).bg(accent.opacity(0.32)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(mono.clone())
                        .text_xs()
                        .font_semibold()
                        .text_color(if is_set {
                            accent
                        } else {
                            cx.theme().muted_foreground
                        })
                        .cursor_pointer()
                        .on_mouse_down(
                            gpui::MouseButton::Right,
                            cx.listener(move |this, _, _, cx| {
                                this.slice_lsb = bit.min(this.slice_msb);
                                cx.notify();
                            }),
                        )
                        .on_click(cx.listener(move |this, ev: &gpui::ClickEvent, window, cx| {
                            if ev.modifiers().shift {
                                this.slice_msb = bit.max(this.slice_lsb);
                            } else {
                                this.toggle_bit(bit);
                                this.sync_input_hex(window, cx);
                            }
                            cx.notify();
                        }))
                        .child(if is_set { "1" } else { "0" }),
                )
        }))
    }
}

#[allow(clippy::too_many_arguments)]
fn radix_card(
    btn_id: &'static str,
    title: &'static str,
    val: String,
    copy_val: String,
    accent: Hsla,
    card_bg: Hsla,
    border: Hsla,
    muted_fg: Hsla,
    mono: gpui::SharedString,
    cx: &mut Context<RadixCalculatorView>,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w(rem_px(180.))
        .overflow_hidden()
        .p_3()
        .gap_1()
        .rounded_lg()
        .border_1()
        .border_color(border)
        .bg(card_bg)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .child(div().text_xs().text_color(muted_fg).child(title))
                .child(
                    Button::new(btn_id)
                        .xsmall()
                        .ghost()
                        .icon(IconName::Copy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_val.clone()));
                            this.copy_notice = Some(format!("已复制 {}", title));
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .w_full()
                .truncate()
                .font_family(mono)
                .text_sm()
                .font_semibold()
                .text_color(accent)
                .child(val),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disambiguates_unprefixed_digits_and_supports_64bit_masks() {
        let (v_dec, basis, alt_hex) =
            parse_u64_disambiguated("20004000", RadixInputMode::AutoPrefix, u32::MAX as u64)
                .unwrap();
        assert_eq!(v_dec, 20_004_000);
        assert!(basis.starts_with("DEC"));
        assert_eq!(alt_hex, Some(0x2000_4000));

        let (v_hex, _, _) =
            parse_u64_disambiguated("20004000", RadixInputMode::Hex, u32::MAX as u64).unwrap();
        assert_eq!(v_hex, 0x2000_4000);

        let (v64, _, _) = parse_u64_disambiguated(
            "0x1122334455667788",
            RadixInputMode::AutoPrefix,
            u64::MAX,
        )
        .unwrap();
        assert_eq!(v64, 0x1122_3344_5566_7788);
    }
}
