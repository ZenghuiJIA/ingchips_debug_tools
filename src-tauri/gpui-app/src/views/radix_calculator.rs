use crate::i18n::loc_text;
use gpui::{div, prelude::*, px, rgb, ClipboardItem, Context, Entity, Subscription, Window};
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

pub struct RadixCalculatorView {
    pub value: u32,
    value_input: Entity<InputState>,
    hex_payload_input: Entity<InputState>,
    crc_summary: String,
    copy_notice: Option<String>,
    _subscriptions: Vec<Subscription>,
}

fn parse_u32_flexible(raw: &str) -> Option<u32> {
    let s = raw.trim().replace('_', "");
    if s.is_empty() {
        return None;
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u32::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        u32::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = s.strip_prefix("0o").or_else(|| s.strip_prefix("0O")) {
        u32::from_str_radix(oct, 8).ok()
    } else if s.starts_with('-') {
        s.parse::<i32>().ok().map(|v| v as u32)
    } else {
        s.parse::<u32>()
            .ok()
            .or_else(|| u32::from_str_radix(&s, 16).ok())
    }
}

impl RadixCalculatorView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let value_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入数值 (支持 0x20004FB0 / 115200 / 0b1010 / -1) 按 Enter 应用")
        });
        let hex_payload_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入 HEX 字节流计算校验 (如 01 03 00 00 00 02) 按 Enter"));

        let sub1 = cx.subscribe_in(&value_input, window, |this, input, ev: &InputEvent, _window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let raw = input.read(cx).value().to_string();
                if let Some(v) = parse_u32_flexible(&raw) {
                    this.value = v;
                    this.copy_notice = Some(format!("已应用数值 0x{:08X}", v));
                } else {
                    this.copy_notice = Some("无法解析数值格式".into());
                }
                cx.notify();
            }
        });
        let sub2 = cx.subscribe_in(&hex_payload_input, window, |this, input, ev: &InputEvent, _window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let txt = input.read(cx).value().to_string();
                let target = if txt.trim().is_empty() { "01 03 00 00 00 02" } else { txt.as_str() };
                this.recompute_crc(target);
                cx.notify();
            }
        });

        let mut this = Self {
            value: 0x2000_4FB0,
            value_input,
            hex_payload_input,
            crc_summary: String::new(),
            copy_notice: None,
            _subscriptions: vec![sub1, sub2],
        };
        this.recompute_crc("01 03 00 00 00 02");
        this
    }

    pub fn toggle_bit(&mut self, bit: u32) {
        if bit < 32 {
            self.value ^= 1u32 << bit;
        }
    }

    fn sync_input_hex(&self, window: &mut Window, cx: &mut Context<Self>) {
        let hex = format!("0x{:08X}", self.value);
        self.value_input.update(cx, |inp, cx| inp.set_value(hex, window, cx));
    }

    pub fn recompute_crc(&mut self, input: &str) {
        match parse_hex_bytes(input) {
            Ok(bytes) if !bytes.is_empty() => {
                let s8 = checksum8(&bytes);
                let x8 = xor8(&bytes);
                let m16 = crc16_modbus(&bytes);
                let c16 = crc16_ccitt(&bytes);
                let c32 = crc32_ieee(&bytes);
                self.crc_summary = format!(
                    "Bytes={} | SUM8=0x{:02X} | XOR8=0x{:02X} | CRC16-Modbus=0x{:04X} | CRC16-CCITT=0x{:04X} | CRC32=0x{:08X}",
                    bytes.len(), s8, x8, m16, c16, c32
                );
            }
            Ok(_) => self.crc_summary = "请输入至少 1 字节 HEX 数据".into(),
            Err(e) => self.crc_summary = format!("解析错误: {}", e),
        }
    }
}

impl Render for RadixCalculatorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let is_dark = theme.mode.is_dark();
        let bg = theme.background;
        let card_bg = theme.secondary;
        let border = theme.border;
        let muted_fg = theme.muted_foreground;
        let accent = theme.primary;

        let f32_val = f32::from_bits(self.value);
        let signed = self.value as i32;

        let hex_str = format!("0x{:08X}", self.value);
        let dec_display = format!("{} / {}", self.value, signed);
        let dec_copy = format!("{}", self.value);
        let oct_str = format!("0o{:o}", self.value);
        let f32_str = format!("{:.6e}", f32_val);
        let mono = theme.mono_font_family.clone();
        let f32_accent: gpui::Hsla = if is_dark { rgb(0xa78bfa).into() } else { rgb(0x6d28d9).into() };

        v_flex()
            .id("radix-calc-scroll")
            .size_full()
            .overflow_y_scroll()
            .bg(bg)
            .p_4()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_base()
                                    .font_semibold()
                                    .child(loc_text(
                                        "嵌入式程序员进制转换 & 实时校验计算器 (32-bit)",
                                        "嵌入式程式員進位轉換 & 即時校驗計算器 (32-bit)",
                                        "Embedded Programmer Radix & Checksum Calculator (32-bit)",
                                    )),
                            )
                            .when_some(self.copy_notice.clone(), |this, note| {
                                if note.contains("无法解析") || note.contains("失败") || note.contains("错误") {
                                    this.child(Tag::danger().xsmall().child(note))
                                } else {
                                    this.child(Tag::success().xsmall().child(note))
                                }
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(Button::new("calc-shl").xsmall().label("<< 1").on_click(cx.listener(|this, _, window, cx| {
                                this.value = this.value.wrapping_shl(1);
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-shr").xsmall().label(">> 1").on_click(cx.listener(|this, _, window, cx| {
                                this.value = this.value.wrapping_shr(1);
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-not").xsmall().label("NOT (~)").on_click(cx.listener(|this, _, window, cx| {
                                this.value = !this.value;
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-swap").xsmall().label("Swap Endian").on_click(cx.listener(|this, _, window, cx| {
                                this.value = this.value.swap_bytes();
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            })))
                            .child(Button::new("calc-clr").xsmall().danger().label("CLR").on_click(cx.listener(|this, _, window, cx| {
                                this.value = 0;
                                this.sync_input_hex(window, cx);
                                cx.notify();
                            }))),
                    ),
            )
            // Direct Value Input + Presets
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(Input::new(&self.value_input).small()))
                    .child(
                        Button::new("calc-apply")
                            .small()
                            .primary()
                            .label("应用数值")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let raw = this.value_input.read(cx).value().to_string();
                                if let Some(v) = parse_u32_flexible(&raw) {
                                    this.value = v;
                                    this.copy_notice = Some(format!("已应用 0x{:08X}", v));
                                } else {
                                    this.copy_notice = Some("无法解析数值".into());
                                }
                                cx.notify();
                            })),
                    )
                    .child(Button::new("pre-sram").xsmall().ghost().label("0x20000000").on_click(cx.listener(|this, _, window, cx| {
                        this.value = 0x2000_0000;
                        this.sync_input_hex(window, cx);
                        cx.notify();
                    })))
                    .child(Button::new("pre-periph").xsmall().ghost().label("0x40001000").on_click(cx.listener(|this, _, window, cx| {
                        this.value = 0x4000_1000;
                        this.sync_input_hex(window, cx);
                        cx.notify();
                    })))
                    .child(Button::new("pre-all1").xsmall().ghost().label("0xFFFFFFFF").on_click(cx.listener(|this, _, window, cx| {
                        this.value = 0xFFFF_FFFF;
                        this.sync_input_hex(window, cx);
                        cx.notify();
                    }))),
            )
            // Synchronized representations with 1-click copy (high-contrast on both Light & Dark themes)
            .child(
                h_flex()
                    .gap_3()
                    .child(radix_card("copy-hex", "HEX", hex_str.clone(), hex_str.clone(), rgb(0x059669).into(), card_bg, border, muted_fg, mono.clone(), cx))
                    .child(radix_card("copy-dec", "DEC (u32 / i32)", dec_display, dec_copy, rgb(0x0284c7).into(), card_bg, border, muted_fg, mono.clone(), cx))
                    .child(radix_card("copy-oct", "OCT", oct_str.clone(), oct_str, rgb(0xd97706).into(), card_bg, border, muted_fg, mono.clone(), cx))
                    .child(radix_card("copy-f32", "IEEE-754 Float32", f32_str.clone(), f32_str, f32_accent, card_bg, border, muted_fg, mono.clone(), cx)),
            )
            // 32-bit Interactive Bit Toggle Grid (2 rows of 16 bits)
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(card_bg)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(muted_fg)
                            .child("32-Bit 寄存器位操作矩阵（点击任意位实时翻转）"),
                    )
                    .child(self.render_bit_row(31, 16, accent, border, cx))
                    .child(self.render_bit_row(15, 0, accent, border, cx)),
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
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(accent)
                            .child("原生 Rust 查表校验计算 (hil-desktop-core::checksum)"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.hex_payload_input).small()))
                            .child(
                                Button::new("calc-crc-btn")
                                    .small()
                                    .primary()
                                    .label("计算 CRC / SUM / XOR")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let txt = this.hex_payload_input.read(cx).value().to_string();
                                        let target = if txt.trim().is_empty() { "01 03 00 00 00 02" } else { txt.as_str() };
                                        this.recompute_crc(target);
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(Tag::secondary().small().child(self.crc_summary.clone())),
            )
    }
}

impl RadixCalculatorView {
    fn render_bit_row(
        &self,
        high: u32,
        low: u32,
        accent: gpui::Hsla,
        border: gpui::Hsla,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        h_flex().gap_1().children((low..=high).rev().map(|bit| {
            let is_set = ((self.value >> bit) & 1) == 1;
            let nibble_gap = bit != low && bit % 4 == 0;
            v_flex()
                .items_center()
                .gap_0p5()
                .when(nibble_gap, |this| this.mr_2())
                .child(div().text_size(px(10.)).font_family(mono.clone()).text_color(cx.theme().muted_foreground).child(format!("{}", bit)))
                .child(
                    div()
                        .id(("bit-btn", bit as usize))
                        .w(px(30.))
                        .h(px(28.))
                        .rounded_sm()
                        .border_1()
                        .border_color(if is_set { accent } else { border })
                        .bg(if is_set { accent.opacity(0.22) } else { cx.theme().background })
                        .hover(|s| s.border_color(accent).bg(accent.opacity(0.32)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(mono.clone())
                        .text_xs()
                        .font_semibold()
                        .text_color(if is_set { accent } else { cx.theme().muted_foreground })
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_bit(bit);
                            this.sync_input_hex(window, cx);
                            cx.notify();
                        }))
                        .child(if is_set { "1" } else { "0" }),
                )
        }))
    }
}

fn radix_card(
    btn_id: &'static str,
    title: &'static str,
    val: String,
    copy_val: String,
    accent: gpui::Hsla,
    card_bg: gpui::Hsla,
    border: gpui::Hsla,
    muted_fg: gpui::Hsla,
    mono: gpui::SharedString,
    cx: &mut Context<RadixCalculatorView>,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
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
        .child(div().w_full().truncate().font_family(mono).text_sm().font_semibold().text_color(accent).child(val))
}
