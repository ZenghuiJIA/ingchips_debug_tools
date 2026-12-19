use super::pane::SerialSessionPane;
use super::store::push_discrete_log_entry;
use super::types::{now_ms_u64, RightDrawer, SessionTransport};
use crate::i18n::loc_text;
use crate::theme::SemanticColors;
use gpui::{div, prelude::*, Context};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    h_flex, v_flex, ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _,
};
use hil_desktop_core::{
    checksum::{format_hex_bytes, ChecksumAlgo},
    modbus::{build_ascii_request, build_rtu_request, ModbusFunction},
    TxEol, TxFormat,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl SerialSessionPane {
    pub(crate) fn refresh_modbus_preview(&mut self) {
        let frame = build_rtu_request(
            self.modbus_slave,
            self.modbus_func,
            self.modbus_addr,
            self.modbus_qty,
        );
        self.modbus_preview = format!("RTU: {}", format_hex_bytes(&frame));
    }

    #[inline(never)]
    pub(crate) fn render_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        match self.drawer {
            RightDrawer::None => div().into_any_element(),
            RightDrawer::ControlPad => self.render_control_pad_drawer(cx),
            RightDrawer::Protocol => self.render_protocol_drawer(cx),
            RightDrawer::CommandGroup => self.render_command_group_drawer(cx),
            RightDrawer::Triggers => self.render_triggers_drawer(cx),
            RightDrawer::Modbus => self.render_modbus_drawer(cx),
            RightDrawer::IngFlash => self.render_ing_flash_drawer(cx),
        }
    }

    fn render_modbus_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;

        v_flex()
            .w_full()
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(border)
            .bg(card_bg)
            .p_2p5()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_bold()
                    .text_color(sem.info)
                    .child("Modbus RTU / ASCII 构造器"),
            )
            .child(
                v_flex()
                    .p_2p5()
                    .gap_1p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(format!("Slave: 0x{:02X}", self.modbus_slave)),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new(("mb-s-", id_base)).xsmall().label("-").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_slave =
                                                    this.modbus_slave.saturating_sub(1).max(1);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(("mb-s+", id_base)).xsmall().label("+").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_slave =
                                                    this.modbus_slave.saturating_add(1).min(247);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted_fg)
                                    .child(format!("Addr: 0x{:04X}", self.modbus_addr)),
                            )
                            .child(
                                h_flex()
                                    .gap_0p5()
                                    .child(
                                        Button::new(("mb-a-10", id_base))
                                            .xsmall()
                                            .ghost()
                                            .label("-16")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.modbus_addr =
                                                    this.modbus_addr.saturating_sub(16);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("mb-a-", id_base)).xsmall().label("-1").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_addr =
                                                    this.modbus_addr.saturating_sub(1);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(("mb-a+", id_base)).xsmall().label("+1").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_addr =
                                                    this.modbus_addr.saturating_add(1);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(("mb-a+10", id_base))
                                            .xsmall()
                                            .ghost()
                                            .label("+16")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.modbus_addr =
                                                    this.modbus_addr.saturating_add(16);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("mb-a+256", id_base))
                                            .xsmall()
                                            .ghost()
                                            .label("+256")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.modbus_addr =
                                                    this.modbus_addr.saturating_add(256);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_xs().text_color(muted_fg).child(
                                match self.modbus_func {
                                    ModbusFunction::WriteSingleCoil => {
                                        format!("Coil: 0x{:04X}", self.modbus_qty)
                                    }
                                    ModbusFunction::WriteSingleRegister => format!(
                                        "Val: 0x{:04X} ({})",
                                        self.modbus_qty, self.modbus_qty
                                    ),
                                    _ => format!("Qty: {}", self.modbus_qty),
                                },
                            ))
                            .child(match self.modbus_func {
                                ModbusFunction::WriteSingleCoil => h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new(("mb-c-off", id_base))
                                            .xsmall()
                                            .label("OFF(0)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.modbus_qty = 0x0000;
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("mb-c-on", id_base))
                                            .xsmall()
                                            .primary()
                                            .label("ON(FF00)")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.modbus_qty = 0xFF00;
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            })),
                                    ),
                                ModbusFunction::WriteSingleRegister => h_flex()
                                    .gap_0p5()
                                    .child(
                                        Button::new(("mb-v-100", id_base))
                                            .xsmall()
                                            .ghost()
                                            .label("-100")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.modbus_qty =
                                                    this.modbus_qty.saturating_sub(100);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("mb-q-", id_base)).xsmall().label("-1").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_qty =
                                                    this.modbus_qty.saturating_sub(1);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(("mb-q+", id_base)).xsmall().label("+1").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_qty =
                                                    this.modbus_qty.saturating_add(1);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(("mb-v+100", id_base))
                                            .xsmall()
                                            .ghost()
                                            .label("+100")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.modbus_qty =
                                                    this.modbus_qty.saturating_add(100);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            })),
                                    ),
                                _ => h_flex()
                                    .gap_1()
                                    .child(
                                        Button::new(("mb-q-", id_base)).xsmall().label("-").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_qty =
                                                    this.modbus_qty.saturating_sub(1).max(1);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                    .child(
                                        Button::new(("mb-q+", id_base)).xsmall().label("+").on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.modbus_qty =
                                                    this.modbus_qty.saturating_add(1).min(125);
                                                this.refresh_modbus_preview();
                                                cx.notify();
                                            }),
                                        ),
                                    ),
                            }),
                    )
                    .child(
                        Button::new(("mb-fn", id_base))
                            .xsmall()
                            .label(format!("功能码: {}", self.modbus_func.label()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.modbus_func = match this.modbus_func {
                                    ModbusFunction::ReadCoils => ModbusFunction::ReadDiscreteInputs,
                                    ModbusFunction::ReadDiscreteInputs => {
                                        ModbusFunction::ReadHoldingRegisters
                                    }
                                    ModbusFunction::ReadHoldingRegisters => {
                                        ModbusFunction::ReadInputRegisters
                                    }
                                    ModbusFunction::ReadInputRegisters => {
                                        ModbusFunction::WriteSingleCoil
                                    }
                                    ModbusFunction::WriteSingleCoil => {
                                        ModbusFunction::WriteSingleRegister
                                    }
                                    ModbusFunction::WriteSingleRegister => {
                                        ModbusFunction::ReadCoils
                                    }
                                };
                                this.refresh_modbus_preview();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .p_2()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .font_family(theme.mono_font_family.clone())
                    .text_xs()
                    .text_color(sem.success)
                    .child(self.modbus_preview.clone()),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .child(
                        Button::new(("mb-rtu", id_base))
                            .xsmall()
                            .primary()
                            .label("发 RTU")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let frame = build_rtu_request(
                                    this.modbus_slave,
                                    this.modbus_func,
                                    this.modbus_addr,
                                    this.modbus_qty,
                                );
                                let hex = format_hex_bytes(&frame);
                                this.modbus_preview = format!("RTU: {}", hex);
                                this.send_payload_explicit(
                                    &hex,
                                    TxFormat::Hex,
                                    TxEol::None,
                                    ChecksumAlgo::None,
                                    false,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(("mb-asc", id_base))
                            .xsmall()
                            .label("发 ASCII")
                            .on_click(cx.listener(|this, _, _, cx| {
                                let ascii = build_ascii_request(
                                    this.modbus_slave,
                                    this.modbus_func,
                                    this.modbus_addr,
                                    this.modbus_qty,
                                );
                                this.modbus_preview = format!("ASCII: {}", ascii.trim());
                                this.send_payload_explicit(
                                    &ascii,
                                    TxFormat::Ascii,
                                    TxEol::None,
                                    ChecksumAlgo::None,
                                    false,
                                    cx,
                                );
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_ing_flash_drawer(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = cx.theme();
        let sem = SemanticColors::for_theme(theme.mode.is_dark());
        let border = theme.border;
        let card_bg = theme.secondary;
        let muted_fg = theme.muted_foreground;
        let id_base = self.tab_id * 100;
        let ing_chips = ["ING9188xx", "ING9168xx", "ING20xx"];
        let chip = ing_chips[self.ing_chip_idx % ing_chips.len()];
        let eff_baud = self.effective_baud_rate(cx);

        v_flex()
            .w_full()
            .h_full()
            .flex_shrink_0()
            .overflow_hidden()
            .border_l_1()
            .border_color(border)
            .bg(card_bg)
            .p_2p5()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_bold()
                    .text_color(sem.success)
                    .child(loc_text(
                        "INGChips 串口 ISP 烧录",
                        "INGChips 序列埠 ISP 燒錄",
                        "INGChips UART ISP Flasher",
                    )),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(muted_fg).child("目标芯片:"))
                    .child(
                        Button::new(("ing-chip", id_base))
                            .xsmall()
                            .label(format!("{} @ {}", chip, eff_baud))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ing_chip_idx = (this.ing_chip_idx + 1) % 3;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .p_2p5()
                    .rounded_lg()
                    .border_1()
                    .border_color(border)
                    .bg(theme.background)
                    .text_xs()
                    .text_color(muted_fg)
                    .child(self.ing_file_path.clone().unwrap_or_else(|| {
                        "尚未选择 flash_download.ini 或 .bin 固件文件。烧录期间自动安全挂起串口独占租约，完成后自动恢复连接。".into()
                    })),
            )
            .child(
                Button::new(("ing-ini", id_base))
                    .small()
                    .label("选择 INI / BIN 固件")
                    .on_click(cx.listener(|this, _, _, cx| {
                        let backend = this.backend.clone();
                        cx.spawn(async move |view, cx| {
                            let picked = crate::file_dialog::run_sta_file_dialog(cx, move || {
                                rfd::FileDialog::new()
                                    .add_filter(
                                        "ING Flash Config / Bin",
                                        &["ini", "bin", "hex"],
                                    )
                                    .pick_file()
                            })
                            .await;
                            if let Some(p) = picked {
                                let p_str = p.display().to_string();
                                let _ = view.update(cx, |v, cx| {
                                    v.ing_file_path = Some(p_str.clone());
                                    v.push_sys_log(format!("[ING] 已载入烧录文件: {}", p_str));
                                    backend.notify_success("已选择 ING 烧录固件");
                                    cx.notify();
                                });
                            }
                        })
                        .detach();
                    })),
            )
            .child(
                Button::new(("ing-flash-go", id_base))
                    .small()
                    .primary()
                    .disabled(self.ing_flashing)
                    .label(if self.ing_flashing {
                        "UART ISP 烧录中..."
                    } else {
                        "执行 UART ISP 烧录"
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.ing_flashing {
                            return;
                        }
                        let Some(file_path) = this.ing_file_path.clone() else {
                            this.backend
                                .notify_warn("请先选择 flash_download.ini 或 .bin 文件");
                            return;
                        };
                        let port_name = this
                            .ports
                            .get(this.selected_port_idx)
                            .map(|p| p.port_name.clone())
                            .unwrap_or_default();
                        if port_name.is_empty() {
                            this.backend.notify_warn("请先选择目标串口");
                            return;
                        }
                        let target_baud = this.effective_baud_rate(cx);
                        this.ing_flashing = true;
                        let was_open = this.is_connected.load(Ordering::Acquire);
                        if was_open {
                            this.disconnect_if_open();
                            this.push_sys_log(format!(
                                "[ING] 已安全挂起 {} 终端租约，进入原生 UART ISP 烧录 ({} bps)...",
                                port_name, target_baud
                            ));
                        } else {
                            this.push_sys_log(format!(
                                "[ING] 开始原生 UART ISP 烧录 ({} @ {} bps) → {} ...",
                                chip, target_baud, port_name
                            ));
                        }
                        let is_ini = std::path::Path::new(&file_path)
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("ini"))
                            .unwrap_or(false);
                        let family_id = match this.ing_chip_idx % 3 {
                            0 => "ing918",
                            1 => "ing916",
                            _ => "ing20",
                        };
                        let default_addr = if family_id == "ing918" {
                            "0x00028000"
                        } else {
                            "0x02028000"
                        };
                        let req = hil_runtime::ing::IngFlashRequest {
                            job_id: format!("ing-ui-{}", now_ms_u64()),
                            port_name: port_name.clone(),
                            mode: if is_ini { "ini".into() } else { "single".into() },
                            ini_path: if is_ini { Some(file_path.clone()) } else { None },
                            single_file_path: if is_ini { None } else { Some(file_path.clone()) },
                            single_address: if is_ini { None } else { Some(default_addr.into()) },
                            family: Some(family_id.into()),
                            target_baud: Some(target_baud),
                            manual_boot: Some(false),
                            timeout_sec: Some(25),
                        };
                        let logs_arc = Arc::clone(&this.logs);
                        let st_arc = Arc::clone(&this.rx_stream_state);
                        let dirty_arc = Arc::clone(&this.rx_dirty);
                        let seq_arc = Arc::clone(&this.log_seq);
                        cx.notify();
                        cx.spawn(async move |view, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move {
                                    let last_pct = std::sync::Mutex::new(-1i32);
                                    hil_runtime::ing::run_flash_core(
                                        &req,
                                        &|_job, stage, _cur, _tot, overall_pct, _bps, msg| {
                                            let pct_i = (overall_pct as i32) / 10;
                                            let mut lp = last_pct.lock().unwrap();
                                            if pct_i != *lp || !msg.is_empty() {
                                                *lp = pct_i;
                                                let mut q = logs_arc.lock().unwrap();
                                                let mut st = st_arc.lock().unwrap();
                                                push_discrete_log_entry(
                                                    &mut q,
                                                    &mut st,
                                                    "SYS",
                                                    format!(
                                                        "[ING {} {:3.0}%] {}",
                                                        stage, overall_pct, msg
                                                    ),
                                                    Arc::from(&[][..]),
                                                    now_ms_u64(),
                                                    None,
                                                );
                                                seq_arc.fetch_add(1, Ordering::Relaxed);
                                                dirty_arc.store(true, Ordering::Release);
                                            }
                                        },
                                    )
                                })
                                .await;
                            let _ = view.update(cx, |v, cx| {
                                v.ing_flashing = false;
                                match res {
                                    Ok(()) => {
                                        v.push_sys_log("[ING] 原生 UART ISP 烧录成功完成");
                                        v.backend.notify_success("ING UART ISP 烧录完成");
                                    }
                                    Err(e) => {
                                        v.push_sys_log(format!("[ING] 烧录失败: {}", e));
                                        v.backend.notify_error(format!("ING 烧录失败: {}", e));
                                    }
                                }
                                let still_same_port = v.transport == SessionTransport::Serial
                                    && v.ports
                                        .get(v.selected_port_idx)
                                        .map(|p| p.port_name == port_name)
                                        .unwrap_or(false);
                                if was_open && still_same_port {
                                    v.toggle_connection(cx);
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    })),
            )
            .into_any_element()
    }
}
