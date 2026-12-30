use std::f32::consts::PI as PI32;
use std::sync::OnceLock;

use rune::tok::type_;
use rune::{Color, Cx, El, LoopSpec, ScrollSpec, Shape, Tx, col, el, memo, row, spacer, text};
use rune_kit_core::shell::WindowTitlebar;
use rune_kit_core::{
    Badge, BadgeVariant, Button, ButtonVariant, Callout, ControlSize, Divider, Kit, LineChart,
    PaletteFocus, PaletteSeed, Progress, RollingText, SegmentedControl, Select, SelectAppearance,
    Slider, Switch, root,
};

use crate::apo::ApoMode;
use crate::audio::OutputChannelMode;
use crate::dsp::{LiveSplReading, SmoothingMode};
use crate::eq::{FilterType, TargetCurve};
use crate::ui::{
    ActiveEqSource, AppState, DURATION_LABELS, DURATIONS, FreqRangePreset, LEVEL_LABELS, LEVELS,
    MeasurePhase, Notice, ScanZone, WizardStep,
};

#[cfg(target_os = "macos")]
pub const TITLEBAR_HEIGHT: f32 = 44.0;
#[cfg(not(target_os = "macos"))]
pub const TITLEBAR_HEIGHT: f32 = 48.0;

// ── Midnight Studio Obsidian Palette ────────────────────────────────────────
#[inline] fn bg_canvas() -> Color { Color::srgb(0x0A0D12) }
#[inline] fn bg_titlebar() -> Color { Color::srgb(0x0E121A) }
#[inline] fn bg_card() -> Color { Color::srgb(0x121722) }
#[inline] fn bg_elevated() -> Color { Color::srgb(0x181F2E) }
#[inline] fn bg_tile() -> Color { Color::srgb(0x0D1119) }

#[inline] fn border_subtle() -> Color { Color::srgba(0x94A3_B81C) }
#[inline] fn border_medium() -> Color { Color::srgba(0x94A3_B82E) }

#[inline] fn ink_primary() -> Color { Color::srgb(0xF1F5F9) }
#[inline] fn ink_body() -> Color { Color::srgb(0xCBD5E1) }
#[inline] fn ink_muted() -> Color { Color::srgb(0x7E8DA3) }

#[inline] fn accent_mint() -> Color { Color::srgb(0x2DD4BF) }
#[inline] fn accent_mint_bg() -> Color { Color::srgba(0x2DD4_BF16) }
#[inline] fn accent_mint_border() -> Color { Color::srgba(0x2DD4_BF55) }

#[inline] fn accent_sky() -> Color { Color::srgb(0x38BDF8) }
#[inline] fn accent_sky_bg() -> Color { Color::srgba(0x38BD_F816) }
#[inline] fn accent_sky_border() -> Color { Color::srgba(0x38BD_F855) }

#[inline] fn accent_amber() -> Color { Color::srgb(0xF59E0B) }
#[inline] fn accent_amber_border() -> Color { Color::srgba(0xF59E_0B55) }

#[inline] fn accent_violet() -> Color { Color::srgb(0xA78BFA) }
#[inline] fn accent_coral() -> Color { Color::srgb(0xFB7185) }

static STUDIO_KIT: OnceLock<Kit> = OnceLock::new();

fn studio_kit() -> &'static Kit {
    STUDIO_KIT.get_or_init(|| {
        let mut k = Kit::from_palette_focus(
            PaletteSeed {
                bg: bg_canvas(),
                fg: ink_primary(),
                accent: accent_mint(),
            },
            PaletteFocus::Accent,
        );
        k.c.page = bg_canvas();
        k.c.bg_base = bg_canvas();
        k.c.bg_deep = bg_titlebar();
        k.c.layer_01 = bg_card();
        k.c.layer_02 = bg_elevated();
        k.c.border_weak = border_subtle();
        k.c.border_base = border_medium();
        k.c.text_strong = ink_primary();
        k.c.text_base = ink_body();
        k.c.text_weak = ink_muted();
        k.c.text_muted = ink_muted();
        k.c.bg_accent = accent_mint();
        k.c.text_accent = accent_mint();
        k.c.icon_accent = accent_mint();
        k.radius.sm = 6.0;
        k.radius.md = 10.0;
        k.radius.lg = 12.0;
        k
    })
}

fn format_freq_label(hz: f64) -> String {
    if hz >= 1000.0 {
        let khz = hz / 1000.0;
        if (khz - khz.round()).abs() < 0.08 {
            format!("{:.0}k", khz)
        } else {
            format!("{:.1}k", khz)
        }
    } else {
        format!("{:.0}", hz)
    }
}

fn section_title(label: &str, k: &Kit) -> El {
    text(label).font(type_::LABEL).color(k.c.text_strong)
}

fn subtle_label(label: impl Into<String>, k: &Kit) -> El {
    text(label.into()).font(k.ty.small).color(k.c.text_weak)
}

fn card_box(k: &Kit) -> El {
    col()
        .w_full()
        .padding(18.0)
        .gap(14.0)
        .radius(12.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_weak)
}

fn status_dot(color: Color) -> El {
    el().size(7.0, 7.0).radius(3.5).fill(color)
}

fn glow_dot(color: Color) -> El {
    el().size(13.0, 13.0)
        .radius(6.5)
        .fill(color.alpha(0.18))
        .center()
        .child(el().size(7.0, 7.0).radius(3.5).fill(color))
}

fn studio_grid_lines(w: f32, h: f32, color: Color) -> Shape {
    let mut sh = Shape::new();
    for i in 1..=4 {
        let x = w * (i as f32 / 5.0);
        sh = sh.stroke(vec![[x, 13.0], [x, h - 10.0]], 0.75, color);
    }
    for i in 1..=2 {
        let y = 13.0 + (h - 23.0) * (i as f32 / 3.0);
        sh = sh.stroke(vec![[14.0, y], [w - 14.0, y]], 0.75, color);
    }
    sh
}

fn mini_brand_mark() -> El {
    el().size(26.0, 26.0)
        .radius(7.0)
        .fill(bg_elevated())
        .border(1.0, accent_mint_border())
        .shape_with(|[w, h], _scale| {
            let cy = h * 0.5;
            let wave = |amp: f32, freq: f32, phase: f32| -> Vec<[f32; 2]> {
                (0..=24)
                    .map(|i| {
                        let t = i as f32 / 24.0;
                        let env = (t * PI32).sin();
                        let x = 4.0 + t * (w - 8.0);
                        let y = cy + env * amp * (t * freq * PI32 + phase).sin();
                        [x, y]
                    })
                    .collect()
            };
            Shape::new()
                .stroke(wave(6.0, 2.2, 0.2), 1.5, accent_mint())
                .stroke(wave(4.0, 2.8, -0.9), 1.2, accent_sky())
        })
}

/// Top-down studio room & listening-position visualizer.
fn room_position_visualizer(zone: ScanZone, animate: bool, k: &Kit) -> El {
    let w = 188.0_f32;
    let h = 114.0_f32;
    let head_x = w * 0.5;
    let head_y = h * 0.66;

    let vis_key = match (zone, animate) {
        (ScanZone::ListeningPosition, false) => "room_vis_listen",
        (ScanZone::ListeningPosition, true) => "room_vis_listen_anim",
        (ScanZone::RoomScan, false) => "room_vis_room",
        (ScanZone::RoomScan, true) => "room_vis_room_anim",
        (ScanZone::Combined, false) => "room_vis_combined",
        (ScanZone::Combined, true) => "room_vis_combined_anim",
    };

    let base = memo(vis_key, (zone as u8, animate), || {
        el().absolute(0.0, 0.0)
            .size(w, h)
            .shape_with(move |[bw, bh], _scale| {
                let cx = bw * 0.5;
                let hy = bh * 0.66;

                let circle = |ox: f32, oy: f32, r: f32, segs: usize| -> Vec<[f32; 2]> {
                    (0..=segs)
                        .map(|i| {
                            let a = (i as f32 / segs as f32) * 2.0 * PI32;
                            [ox + r * a.cos(), oy + r * a.sin()]
                        })
                        .collect()
                };

                let arc = |ox: f32, oy: f32, r: f32, a0: f32, a1: f32| -> Vec<[f32; 2]> {
                    (0..=16)
                        .map(|i| {
                            let t = i as f32 / 16.0;
                            let a = a0 + t * (a1 - a0);
                            [ox + r * a.cos(), oy + r * a.sin()]
                        })
                        .collect()
                };

                let mut sh = studio_grid_lines(bw, bh, Color::srgba(0x94A3_B814));

                let room_active = matches!(zone, ScanZone::RoomScan | ScanZone::Combined);
                let room_rect = vec![
                    [14.0, 13.0],
                    [bw - 14.0, 13.0],
                    [bw - 14.0, bh - 10.0],
                    [14.0, bh - 10.0],
                    [14.0, 13.0],
                ];
                if room_active {
                    sh = sh
                        .fill(room_rect.clone(), accent_sky_bg())
                        .stroke(room_rect, 1.3, accent_sky().alpha(0.65));
                } else {
                    sh = sh.stroke(room_rect, 1.0, Color::srgba(0x94A3_B822));
                }

                let spk_l = vec![[20.0, 18.0], [34.0, 14.0], [39.0, 26.0], [25.0, 30.0]];
                let spk_r = vec![
                    [bw - 20.0, 18.0],
                    [bw - 34.0, 14.0],
                    [bw - 39.0, 26.0],
                    [bw - 25.0, 30.0],
                ];
                sh = sh
                    .fill(spk_l, Color::srgb(0x475569))
                    .fill(spk_r, Color::srgb(0x475569));

                sh = sh
                    .stroke(arc(32.0, 24.0, 22.0, 0.45, 1.45), 1.0, Color::srgba(0xCBD5_E12E))
                    .stroke(arc(32.0, 24.0, 35.0, 0.45, 1.45), 1.0, Color::srgba(0xCBD5_E116))
                    .stroke(
                        arc(bw - 32.0, 24.0, 22.0, PI32 - 1.45, PI32 - 0.45),
                        1.0,
                        Color::srgba(0xCBD5_E12E),
                    )
                    .stroke(
                        arc(bw - 32.0, 24.0, 35.0, PI32 - 1.45, PI32 - 0.45),
                        1.0,
                        Color::srgba(0xCBD5_E116),
                    );

                let listen_active = matches!(zone, ScanZone::ListeningPosition | ScanZone::Combined);
                if listen_active {
                    sh = sh
                        .fill(circle(cx, hy, 22.0, 32), accent_mint_bg())
                        .stroke(circle(cx, hy, 22.0, 32), 1.4, accent_mint());
                } else {
                    sh = sh.stroke(circle(cx, hy, 20.0, 28), 1.0, Color::srgba(0x94A3_B826));
                }

                sh = sh
                    .stroke(
                        arc(cx, hy + 13.0, 11.0, PI32 * 1.15, PI32 * 1.85),
                        1.4,
                        Color::srgba(0xE2E8_F066),
                    )
                    .fill(circle(cx, hy, 6.2, 20), ink_primary())
                    .stroke(vec![[cx - 8.2, hy], [cx - 6.2, hy]], 1.4, ink_primary())
                    .stroke(vec![[cx + 6.2, hy], [cx + 8.2, hy]], 1.4, ink_primary());

                sh
            })
    });

    let mut box_el = el()
        .size(w, h)
        .radius(10.0)
        .fill(bg_tile())
        .border(1.0, k.c.border_weak)
        .child(base);

    if animate {
        let (rx, ry, r_sz, color) = match zone {
            ScanZone::ListeningPosition => (head_x - 24.0, head_y - 24.0, 48.0, accent_mint().alpha(0.6)),
            ScanZone::RoomScan | ScanZone::Combined => (head_x - 52.0, head_y - 52.0, 104.0, accent_sky().alpha(0.55)),
        };
        let pulse = el()
            .absolute(rx, ry)
            .size(r_sz, r_sz)
            .radius(r_sz * 0.5)
            .border(1.2, color)
            .looping(LoopSpec::scale(2.4, 0.0, 0.45, 1.05));
        box_el = box_el.child(pulse);
    }

    box_el
}

/// Segmented studio VU meter for active measurements.
fn live_mic_meter(rms_dbfs: f32, k: &Kit) -> El {
    let norm = ((rms_dbfs + 65.0) / 55.0).clamp(0.08, 1.0);
    let weights = [0.42_f32, 0.65, 0.84, 0.96, 1.0, 0.92, 0.78, 0.58, 0.38];
    let total_ticks = 8usize;
    let mut bars = row().gap(5.0).items_end();
    for (i, &w) in weights.iter().enumerate() {
        let lit = ((norm * w * total_ticks as f32).round() as usize).clamp(1, total_ticks);
        let mut stack = col().gap(3.0);
        for t in (0..total_ticks).rev() {
            let color = if t >= lit {
                Color::srgba(0x94A3_B816)
            } else if t >= 7 {
                accent_coral()
            } else if t >= 5 {
                accent_amber()
            } else if i % 2 == 0 {
                accent_mint()
            } else {
                accent_sky()
            };
            stack = stack.child(el().w(7.0).h(5.0).radius(1.5).fill(color));
        }
        bars = bars.child(stack);
    }

    col()
        .gap(8.0)
        .items_center()
        .padding(12.0)
        .radius(10.0)
        .fill(bg_tile())
        .border(1.0, k.c.border_weak)
        .child(bars)
        .child(subtle_label("Mikrofonpegel", k))
}

// ── Frameless Custom Titlebar ───────────────────────────────────────────────

fn nav_tab(
    label: String,
    active: bool,
    disabled: bool,
    key: &'static str,
    on_click: impl Fn(&mut AppState) + 'static,
    k: &Kit,
) -> El {
    let base = row()
        .key(key)
        .px(12.0)
        .h(28.0)
        .radius(7.0)
        .center_y()
        .fill(if active { bg_elevated() } else { Color::TRANSPARENT })
        .border(1.0, if active { border_medium() } else { Color::TRANSPARENT })
        .child(
            text(label)
                .font(if active { k.ty.small_medium } else { k.ty.small })
                .color(if disabled {
                    Color::srgba(0x7E8D_A366)
                } else if active {
                    ink_primary()
                } else {
                    ink_muted()
                }),
        );
    if disabled {
        base
    } else {
        base.hover(Color::srgba(0x94A3_B818))
            .on_press(on_click)
    }
}

fn build_titlebar(s: &AppState, cx: &mut Cx<AppState>, k: &Kit) -> El {
    #[cfg(target_os = "windows")]
    cx.caption_color(ink_body());
    cx.titlebar_height(TITLEBAR_HEIGHT);

    let is_measuring = matches!(
        s.measure_phase,
        MeasurePhase::Running { .. } | MeasurePhase::TruePlayRunning { .. }
    );
    let measure_active = matches!(s.step, WizardStep::Prepare | WizardStep::Measuring);
    let review_active = s.step == WizardStep::Review;
    let history_active = s.step == WizardStep::History;

    let history_label = if s.history_entries.is_empty() {
        "Verlauf".to_string()
    } else {
        format!("Verlauf ({})", s.history_entries.len())
    };

    let center_nav = row()
        .px(3.0)
        .py(3.0)
        .gap(2.0)
        .radius(9.0)
        .fill(bg_tile())
        .border(1.0, k.c.border_weak)
        .center_y()
        .child(nav_tab(
            if is_measuring {
                "Messung läuft…".into()
            } else {
                "Messen".into()
            },
            measure_active,
            false,
            "nav_measure",
            |s: &mut AppState| {
                if !matches!(
                    s.measure_phase,
                    MeasurePhase::Running { .. } | MeasurePhase::TruePlayRunning { .. }
                ) {
                    s.step = WizardStep::Prepare;
                } else {
                    s.step = WizardStep::Measuring;
                }
                s.bump_content_rev();
            },
            k,
        ))
        .child(nav_tab(
            "Ergebnis".into(),
            review_active,
            s.solution.is_none() || is_measuring,
            "nav_review",
            |s: &mut AppState| {
                if s.solution.is_some() {
                    s.step = WizardStep::Review;
                    s.bump_content_rev();
                }
            },
            k,
        ))
        .child(nav_tab(
            history_label,
            history_active,
            is_measuring,
            "nav_history",
            |s: &mut AppState| s.open_history(),
            k,
        ));

    let eq_is_on = s.apo_status.mode == ApoMode::RuneEq;
    let active_dot = match s.apo_status.mode {
        ApoMode::RuneEq => accent_mint(),
        ApoMode::Bypass => accent_amber(),
        ApoMode::PeaceEq => accent_sky(),
        ApoMode::Custom => accent_violet(),
        ApoMode::NotInstalled => accent_coral(),
    };

    let active_pill = row()
        .key("titlebar_active_eq")
        .px(10.0)
        .h(28.0)
        .gap(7.0)
        .radius(7.0)
        .center_y()
        .fill(if eq_is_on { accent_mint_bg() } else { bg_tile() })
        .border(
            1.0,
            if eq_is_on {
                accent_mint_border()
            } else {
                k.c.border_weak
            },
        )
        .hover(Color::srgba(0x94A3_B81C))
        .on_press(|s: &mut AppState| {
            if !matches!(
                s.measure_phase,
                MeasurePhase::Running { .. } | MeasurePhase::TruePlayRunning { .. }
            ) {
                s.open_history();
            }
        })
        .child(status_dot(active_dot))
        .child(
            text(s.active_eq_summary_label())
                .font(k.ty.small_medium)
                .color(if eq_is_on { ink_primary() } else { ink_body() })
                .truncate(),
        );

    let settings_btn = row()
        .key("btn_toggle_settings")
        .px(11.0)
        .h(28.0)
        .radius(7.0)
        .center_y()
        .fill(if s.show_settings { bg_elevated() } else { Color::TRANSPARENT })
        .border(
            1.0,
            if s.show_settings {
                border_medium()
            } else {
                k.c.border_weak
            },
        )
        .hover(Color::srgba(0x94A3_B81C))
        .on_press(|s: &mut AppState| {
            s.show_settings = !s.show_settings;
            s.bump_content_rev();
        })
        .child(
            text("Einstellungen")
                .font(k.ty.small_medium)
                .color(if s.show_settings { ink_primary() } else { ink_body() }),
        );

    let brand = row()
        .gap(9.0)
        .center_y()
        .child(mini_brand_mark())
        .child(
            text("Silent Room EQ")
                .font(type_::LABEL)
                .color(ink_primary()),
        );

    WindowTitlebar::from_insets(cx.chrome_insets())
        .height(TITLEBAR_HEIGHT)
        .leading_padding(if cfg!(target_os = "macos") { 10.0 } else { 14.0 })
        .fill(k.c.bg_deep)
        .gap(8.0)
        .leading(brand)
        .center(center_nav)
        .trailing(active_pill)
        .trailing(settings_btn)
        .build(k)
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
}

fn build_notice_banner(s: &AppState, k: &Kit) -> Option<El> {
    let notice = s.notice.as_ref()?;
    let callout = match notice {
        Notice::Info(msg) => Callout::info().banner().description(msg.clone()).build(k),
        Notice::Success(msg) => Callout::success().banner().description(msg.clone()).build(k),
        Notice::Error(msg) => Callout::danger().banner().description(msg.clone()).build(k),
    };
    Some(
        row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(callout.grow(1.0).shrink())
            .child(
                Button::new("✕")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Mini)
                    .on_press(|s: &mut AppState| {
                        s.notice = None;
                        s.bump_content_rev();
                    })
                    .build(k)
                    .key("btn_dismiss_notice"),
            ),
    )
}

// ── Screen 1: Prepare (Messen) ──────────────────────────────────────────────

fn hardware_chip(
    label: &str,
    value: String,
    ok: bool,
    key: &'static str,
    k: &Kit,
) -> El {
    row()
        .key(key)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .px(12.0)
        .py(9.0)
        .gap(8.0)
        .items_center()
        .radius(9.0)
        .fill(bg_card())
        .border(1.0, k.c.border_weak)
        .hover(bg_elevated())
        .on_press(|s: &mut AppState| {
            s.show_settings = true;
            s.bump_content_rev();
        })
        .child(status_dot(if ok { accent_mint() } else { accent_coral() }))
        .child(subtle_label(label, k))
        .child(
            text(value)
                .font(k.ty.small_medium)
                .color(ink_body())
                .grow(1.0)
                .shrink()
                .truncate(),
        )
}

fn build_zone_card(
    zone: ScanZone,
    title: &str,
    duration_tag: &str,
    recommended: bool,
    desc: &str,
    selected: bool,
    accent: Color,
    key: &'static str,
    k: &Kit,
) -> El {
    let border = if selected { accent } else { k.c.border_weak };
    let bg = if selected { bg_elevated() } else { bg_card() };

    let mut header = row()
        .w_full()
        .items_center()
        .gap(6.0)
        .child(status_dot(if selected {
            accent
        } else {
            Color::srgba(0x94A3_B838)
        }))
        .child(text(title).font(type_::LABEL).color(ink_primary()))
        .child(subtle_label(duration_tag, k))
        .child(spacer());

    if recommended {
        header = header.child(
            Badge::new("Empfohlen")
                .variant(if selected {
                    BadgeVariant::Success
                } else {
                    BadgeVariant::Subtle
                })
                .build(k),
        );
    } else if selected {
        header = header.child(
            Badge::new("Aktiv")
                .variant(BadgeVariant::Success)
                .build(k),
        );
    }

    col()
        .key(key)
        .grow(1.0)
        .shrink()
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(bg)
        .border(if selected { 1.4 } else { 1.0 }, border)
        .hover(bg_elevated())
        .on_press(move |s: &mut AppState| {
            s.selected_scan_zone = zone;
            s.bump_content_rev();
        })
        .child(header)
        .child(el().w_full().center().child(room_position_visualizer(zone, false, k)))
        .child(subtle_label(desc, k).w_full().wrap())
}

fn build_level_check_card(s: &AppState, k: &Kit) -> El {
    let reading = s.level_check_reading.unwrap_or(LiveSplReading {
        rms_dbfs: s.level_check_rms,
        peak_dbfs: s.level_check_peak,
        dba_slow: 20.0,
        dbc_slow: 20.0,
        ..LiveSplReading::default()
    });
    let calibrated = s.active_calibration().is_some();
    let clipping = reading.peak_dbfs >= -3.0;

    let (status_text, status_variant) = if clipping {
        ("Clipping-Gefahr — Pegel reduzieren!", BadgeVariant::Danger)
    } else if calibrated {
        if reading.dbc_slow < 68.0 {
            ("Zu leise — Lautstärke erhöhen", BadgeVariant::Warning)
        } else if reading.dbc_slow < 74.0 {
            ("Etwas leise (Ziel: 75–83 dB(C))", BadgeVariant::Neutral)
        } else if reading.dbc_slow <= 84.0 {
            ("Optimaler Messpegel (75–83 dB(C))", BadgeVariant::Success)
        } else {
            ("Zu laut — Lautstärke reduzieren", BadgeVariant::Danger)
        }
    } else if reading.rms_dbfs < -50.0 {
        ("Zu leise — Lautstärke erhöhen", BadgeVariant::Warning)
    } else if reading.rms_dbfs < -46.0 {
        ("Etwas leise (Ziel: -46 bis -26 dBFS)", BadgeVariant::Neutral)
    } else if reading.rms_dbfs <= -26.0 {
        ("Optimaler Messpegel", BadgeVariant::Success)
    } else {
        ("Sehr laut — Pegel etwas reduzieren", BadgeVariant::Warning)
    };

    let seg_count = 36usize;
    let mut segs = row().w_full().gap(3.0).items_center();
    if calibrated {
        // Calibrated SPL scale: 45 dB(C) to 105 dB(C), optimal green zone: 75–83 dB(C)
        let norm = ((reading.dbc_slow - 45.0) / 60.0).clamp(0.0, 1.0);
        let lit_count = (norm * seg_count as f32).round() as usize;
        for i in 0..seg_count {
            let db = 45.0 + (i as f32 / (seg_count - 1) as f32) * 60.0;
            let in_optimal = (74.0..=84.0).contains(&db);
            let color = if i < lit_count {
                if db > 84.0 {
                    accent_coral()
                } else if db >= 74.0 {
                    accent_mint()
                } else {
                    accent_sky()
                }
            } else if in_optimal {
                accent_mint().alpha(0.18)
            } else {
                Color::srgba(0x94A3_B816)
            };
            segs = segs.child(el().grow(1.0).h(12.0).radius(2.0).fill(color));
        }
    } else {
        let norm = ((reading.rms_dbfs + 65.0) / 65.0).clamp(0.0, 1.0);
        let lit_count = (norm * seg_count as f32).round() as usize;
        for i in 0..seg_count {
            let db = -65.0 + (i as f32 / (seg_count - 1) as f32) * 65.0;
            let in_optimal = (-46.0..=-26.0).contains(&db);
            let color = if i < lit_count {
                if db > -12.0 {
                    accent_coral()
                } else if db >= -46.0 && db <= -26.0 {
                    accent_mint()
                } else {
                    accent_sky()
                }
            } else if in_optimal {
                accent_mint().alpha(0.18)
            } else {
                Color::srgba(0x94A3_B816)
            };
            segs = segs.child(el().grow(1.0).h(12.0).radius(2.0).fill(color));
        }
    }

    let (scale_left, scale_mid, scale_right) = if calibrated {
        ("45 dB(C)", "Optimal: 75 – 83 dB(C) Slow (Rosa Rauschen)", "105 dB(C)")
    } else {
        ("-65 dBFS", "Optimal: -46 bis -26 dBFS (Rosa Rauschen)", "0 dBFS")
    };

    card_box(k)
        .border(1.0, if calibrated && (74.0..=84.0).contains(&reading.dbc_slow) && !clipping {
            accent_mint_border()
        } else {
            k.c.border_weak
        })
        .child(
            row()
                .w_full()
                .items_center()
                .gap(8.0)
                .child(section_title("Pegel-Check (Rosa Rauschen)", k))
                .child(Badge::new(status_text).variant(status_variant).build(k))
                .child(spacer())
                .child(
                    RollingText::new("lc_dbc", format!("{:.1} dB(C)", reading.dbc_slow))
                        .font(type_::BODY.mono())
                        .color(accent_mint())
                        .build(k),
                )
                .child(subtle_label(format!("{:.1} dB(A)", reading.dba_slow), k))
                .child(subtle_label(
                    format!("RMS {:+.1} · Peak {:+.1} dBFS", reading.rms_dbfs, reading.peak_dbfs),
                    k,
                )),
        )
        .child(
            col()
                .w_full()
                .padding(10.0)
                .gap(6.0)
                .radius(8.0)
                .fill(bg_tile())
                .border(1.0, k.c.border_weak)
                .child(segs)
                .child(
                    row()
                        .w_full()
                        .child(subtle_label(scale_left, k))
                        .child(spacer())
                        .child(subtle_label(scale_mid, k))
                        .child(spacer())
                        .child(subtle_label(scale_right, k)),
                ),
        )
}

fn build_step_prepare(s: &AppState, k: &Kit) -> El {
    let mic_ok = s.selected_input.is_some();
    let mic_short = match (&s.selected_input, s.active_calibration()) {
        (Some(inp), Some(_)) => format!("{inp} · 90° Kal."),
        (Some(inp), None) => inp.clone(),
        (None, _) => "Kein Mikrofon".into(),
    };
    let out_ok = s.selected_output.is_some();
    let out_short = s
        .selected_output
        .clone()
        .unwrap_or_else(|| "Kein Ausgabegerät".into());
    let apo_ok = s.apo_status.installed && s.apo_status.writable;

    // 1. Active Equalizer Status Hero (immediately visible on app restart!)
    let eq_is_on = s.apo_status.mode == ApoMode::RuneEq;
    let can_toggle_master =
        apo_ok && (eq_is_on || !s.history_entries.is_empty() || s.solution.is_some());

    let (hero_title, hero_sub, hero_dot, hero_border) = match s.apo_status.mode {
        ApoMode::RuneEq => {
            if let Some(entry) = s.active_history_entry() {
                let extra = if let Some(ref info) = s.apo_status.active_rune_eq {
                    format!(
                        "  ·  {} Filter  ·  Preamp {:+.1} dB",
                        info.filter_count, info.preamp_db
                    )
                } else {
                    String::new()
                };
                (
                    entry.eq_display_name(s.active_history_target),
                    format!(
                        "Aktiv in {}  ·  Messung vom {}{extra}",
                        s.apo_status.backend_name,
                        entry.formatted_timestamp()
                    ),
                    accent_mint(),
                    accent_mint_border(),
                )
            } else if let Some(ref info) = s.apo_status.active_rune_eq {
                (
                    info.name.clone(),
                    format!(
                        "Aktiv in {}  ·  {} Filter  ·  Preamp {:+.1} dB",
                        s.apo_status.backend_name, info.filter_count, info.preamp_db
                    ),
                    accent_mint(),
                    accent_mint_border(),
                )
            } else {
                (
                    "Silent Room EQ".into(),
                    format!("Aktiv in {}", s.apo_status.backend_name),
                    accent_mint(),
                    accent_mint_border(),
                )
            }
        }
        ApoMode::Bypass => (
            "Equalizer pausiert (Bypass)".into(),
            if let Some(first) = s.history_entries.first() {
                format!(
                    "Letzte Messung im Verlauf: {} ({}) — per Schalter oder im Verlauf aktivierbar",
                    first.name,
                    first.formatted_timestamp()
                )
            } else {
                "Alle Filter aus — starte eine Messung, um deinen Raum zu korrigieren".into()
            },
            accent_amber(),
            accent_amber_border(),
        ),
        ApoMode::PeaceEq => (
            s.apo_status.mode_label(),
            match &s.apo_status.external_eq_name {
                Some(name) => format!(
                    "{} Filter über {name} aktiv",
                    s.apo_status.peace_filter_count
                ),
                None => format!(
                    "{} Filter im externen {} aktiv",
                    s.apo_status.peace_filter_count, s.apo_status.backend_name
                ),
            },
            accent_sky(),
            accent_sky_border(),
        ),
        ApoMode::Custom => (
            format!("Benutzerdefinierte {}-Konfiguration", s.apo_status.short_name),
            format!("Eigene Konfiguration in {} erkannt", s.apo_status.backend_name),
            accent_violet(),
            k.c.border_weak,
        ),
        ApoMode::NotInstalled => (
            format!("{} nicht gefunden", s.apo_status.backend_name),
            format!(
                "Messung & Vorschau möglich — für System-EQ bitte {} installieren",
                s.apo_status.backend_name
            ),
            accent_coral(),
            k.c.border_weak,
        ),
    };

    let mut active_hero = row()
        .w_full()
        .px(16.0)
        .py(14.0)
        .gap(12.0)
        .items_center()
        .radius(12.0)
        .fill(if eq_is_on { bg_elevated() } else { bg_card() })
        .border(1.0, hero_border)
        .child(glow_dot(hero_dot))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(2.0)
                .child(
                    row()
                        .gap(8.0)
                        .items_center()
                        .child(text(hero_title).font(type_::LABEL).color(ink_primary()))
                        .child(
                            Badge::new(if eq_is_on { "Aktiv" } else { "Aus" })
                                .variant(if eq_is_on {
                                    BadgeVariant::Success
                                } else {
                                    BadgeVariant::Subtle
                                })
                                .build(k),
                        ),
                )
                .child(subtle_label(hero_sub, k).w_full().truncate()),
        );

    if can_toggle_master {
        active_hero = active_hero.child(
            Switch::new(eq_is_on)
                .key("prepare_master_eq_switch")
                .label("EQ")
                .on_toggle(|s: &mut AppState| s.toggle_master_eq())
                .build(k),
        );
    }

    if !s.history_entries.is_empty() {
        active_hero = active_hero.child(
            Button::new("Verlauf →")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut AppState| s.open_history())
                .build(k)
                .key("btn_hero_history"),
        );
    }

    // 2. Compact 3-chip Hardware Readiness Strip (click any chip to open Settings)
    let hw_strip = row()
        .w_full()
        .gap(10.0)
        .child(hardware_chip("Mikrofon", mic_short, mic_ok, "chip_mic", k))
        .child(hardware_chip("Ausgabe", out_short, out_ok, "chip_out", k))
        .child(hardware_chip(
            s.apo_status.short_name,
            if apo_ok {
                "Bereit (Schreibbar)".into()
            } else {
                s.apo_status.mode_label()
            },
            apo_ok,
            "chip_apo",
            k,
        ));

    // 3. Measurement Mode Selector (3 clean direct-click cards, no duplicate buttons)
    let mode_section = col()
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .items_center()
                .child(section_title("Neue Raumkorrektur messen", k))
                .child(spacer())
                .child(subtle_label("UMIK-1 senkrecht zur Decke (90°) halten", k)),
        )
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_start()
                .child(build_zone_card(
                    ScanZone::ListeningPosition,
                    "Hörposition",
                    "~15 s",
                    false,
                    "Mikrofon langsam ±25 cm rund um deinen Kopf bewegen.",
                    s.selected_scan_zone == ScanZone::ListeningPosition,
                    accent_mint(),
                    "mode_listen",
                    k,
                ))
                .child(build_zone_card(
                    ScanZone::RoomScan,
                    "Raum-EQ",
                    "~20 s",
                    false,
                    "Mikrofon langsam durch den gesamten Hörbereich bewegen.",
                    s.selected_scan_zone == ScanZone::RoomScan,
                    accent_sky(),
                    "mode_room",
                    k,
                ))
                .child(build_zone_card(
                    ScanZone::Combined,
                    "Kombi",
                    "~35 s",
                    true,
                    "Hörposition (Mitten/Höhen) + Raum-EQ (Bass) perfekt vereint.",
                    s.selected_scan_zone == ScanZone::Combined,
                    accent_mint(),
                    "mode_combined",
                    k,
                )),
        );

    let mut content = col()
        .w(880.0)
        .shrink()
        .gap(18.0)
        .px(24.0)
        .pt(32.0)
        .pb(24.0);

    if let Some(banner) = build_notice_banner(s, k) {
        content = content.child(banner);
    }

    content = content
        .child(active_hero)
        .child(hw_strip)
        .child(mode_section);

    if s.level_check_running || s.level_check_has_result {
        content = content.child(build_level_check_card(s, k));
    }

    let cta_row = row()
        .w_full()
        .pt(4.0)
        .gap(10.0)
        .items_center()
        .child(
            Button::new("Messung starten")
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Large)
                .on_press(|s: &mut AppState| s.start_selected_measurement())
                .build(k)
                .key("btn_start_wizard"),
        )
        .child(
            Button::new(if s.level_check_running {
                "Pegel-Test stoppen"
            } else {
                "Pegel testen"
            })
            .variant(if s.level_check_running {
                ButtonVariant::Danger
            } else {
                ButtonVariant::Outline
            })
            .control_size(ControlSize::Large)
            .on_press(|s: &mut AppState| {
                if s.level_check_running {
                    s.stop_level_check();
                } else {
                    s.start_level_check();
                }
            })
            .build(k)
            .key("btn_level_check"),
        )
        .child(spacer())
        .child(
            Button::new("5s Sweep")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut AppState| s.start_real_measurement())
                .build(k)
                .key("btn_quick_sweep"),
        )
        .child(
            Button::new("Demo")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut AppState| s.run_simulated_measurement())
                .build(k)
                .key("btn_demo_wizard"),
        );

    content = content.child(cta_row);

    col()
        .grow(1.0)
        .h_full()
        .shrink()
        .items_center()
        .scroll(ScrollSpec { stick_bottom: false })
        .child(content)
}

// ── Screen 2: Measuring ─────────────────────────────────────────────────────

fn build_step_measuring(s: &AppState, k: &Kit) -> El {
    let mut inner = col()
        .w_full()
        .padding(24.0)
        .gap(16.0)
        .scroll(ScrollSpec { stick_bottom: false });

    let phase_title = if s.pending_room_phase {
        "Phase 1 abgeschlossen — bereit für Raum-Scan"
    } else if s.current_scan_zone == ScanZone::ListeningPosition {
        "Hörposition wird vermessen…"
    } else {
        "Raum-EQ wird vermessen…"
    };

    inner = inner.child(
        row()
            .w_full()
            .items_center()
            .gap(10.0)
            .child(glow_dot(accent_mint()))
            .child(text(phase_title).font(type_::TITLE).color(ink_primary()))
            .child(spacer())
            .child(
                Badge::new(format!("{}: Flat (0 dB)", s.apo_status.short_name))
                    .variant(BadgeVariant::Success)
                    .build(k),
            ),
    );

    if let Some(banner) = build_notice_banner(s, k) {
        inner = inner.child(banner);
    }

    if s.pending_room_phase {
        inner = inner.child(
            card_box(k)
                .border(1.0, accent_mint_border())
                .child(
                    row()
                        .w_full()
                        .gap(18.0)
                        .items_center()
                        .child(room_position_visualizer(ScanZone::RoomScan, false, k))
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .gap(8.0)
                                .child(
                                    text("Hörposition erfasst!")
                                        .font(type_::TITLE)
                                        .color(ink_primary()),
                                )
                                .child(
                                    subtle_label(
                                        "Für Phase 2 (Raum-EQ, 20 s) aufstehen und das UMIK-1 langsam durch den gesamten Sitzbereich bewegen.",
                                        k,
                                    )
                                    .w_full()
                                    .wrap(),
                                )
                                .child(
                                    row()
                                        .gap(10.0)
                                        .child(
                                            Button::new("Phase 2: Raum-Scan starten")
                                                .variant(ButtonVariant::Contrast)
                                                .control_size(ControlSize::Large)
                                                .on_press(|s: &mut AppState| {
                                                    s.start_additional_zone(ScanZone::RoomScan)
                                                })
                                                .build(k)
                                                .key("btn_start_phase2"),
                                        )
                                        .child(
                                            Button::new("Direkt zum Ergebnis")
                                                .variant(ButtonVariant::Outline)
                                                .control_size(ControlSize::Large)
                                                .on_press(|s: &mut AppState| {
                                                    s.active_eq_source =
                                                        ActiveEqSource::ListeningPosition;
                                                    s.finish_and_go_review(
                                                        "Hörposition übernommen — neuer EQ aktiviert!"
                                                            .into(),
                                                    );
                                                })
                                                .build(k)
                                                .key("btn_skip_phase2"),
                                        ),
                                ),
                        ),
                ),
        );
    } else {
        let (progress_el, stability_val, rms_val, frames_val, is_trueplay) = match s.measure_phase {
            MeasurePhase::TruePlayRunning {
                elapsed_sec,
                max_sec,
                frames_captured,
                stability_pct,
                rms_dbfs,
            } => {
                let frac = (elapsed_sec / max_sec.max(1.0)).clamp(0.0, 1.0);
                let label = if s.current_scan_zone == ScanZone::ListeningPosition {
                    format!("Hörposition-Scan ({:.1} s / {:.0} s)", elapsed_sec, max_sec)
                } else {
                    format!("Raum-EQ-Scan ({:.1} s / {:.0} s)", elapsed_sec, max_sec)
                };
                (
                    Progress::new(Some(frac)).label(label).show_value().build(k),
                    stability_pct,
                    rms_dbfs,
                    frames_captured,
                    true,
                )
            }
            MeasurePhase::Running {
                fraction,
                rms_dbfs,
                ref stage,
            } => (
                Progress::new(Some(fraction)).label(stage.clone()).show_value().build(k),
                (fraction * 100.0).clamp(0.0, 100.0),
                rms_dbfs,
                0,
                false,
            ),
            MeasurePhase::Idle => (
                Progress::new(Some(0.0)).label("Wird vorbereitet…").build(k),
                0.0,
                -60.0,
                0,
                true,
            ),
        };

        let stat_tile = |label: &'static str, key: &'static str, val: String, color: Color| {
            col()
                .grow(1.0)
                .padding(10.0)
                .gap(4.0)
                .radius(9.0)
                .fill(bg_tile())
                .border(1.0, k.c.border_weak)
                .child(subtle_label(label, k))
                .child(RollingText::new(key, val).font(type_::TITLE).color(color).build(k))
        };

        inner = inner.child(
            card_box(k).child(
                row()
                    .w_full()
                    .gap(18.0)
                    .items_center()
                    .child(room_position_visualizer(s.current_scan_zone, true, k))
                    .child(
                        col()
                            .grow(1.0)
                            .shrink()
                            .gap(12.0)
                            .child(progress_el)
                            .child(
                                row()
                                    .w_full()
                                    .gap(10.0)
                                    .child(stat_tile("Frames", "tp_frames", format!("{frames_val}"), ink_primary()))
                                    .child(stat_tile("Stabilität", "tp_stab", format!("{:.0}%", stability_val), accent_mint()))
                                    .child(stat_tile("Pegel", "tp_rms", format!("{:.1} dB", rms_val), accent_sky())),
                            ),
                    )
                    .child(live_mic_meter(rms_val, k)),
            ),
        );

        let mut actions = row().w_full().gap(10.0).items_center();
        if is_trueplay {
            actions = actions.child(
                Button::new("Fertig & Auswerten")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Large)
                    .on_press(|s: &mut AppState| s.stop_trueplay_scan())
                    .build(k)
                    .key("btn_finish_trueplay"),
            );
        }
        actions = actions.child(
            Button::new("Abbrechen")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Large)
                .on_press(|s: &mut AppState| s.cancel_active_measurement())
                .build(k)
                .key("btn_cancel_measure"),
        );

        let cached_smoothed = s.review_smoothed_cached();
        let owned_smoothed;
        let smoothed_opt = if cached_smoothed.is_some() {
            cached_smoothed
        } else {
            owned_smoothed = s.smoothed_response();
            owned_smoothed.as_ref()
        };
        let chart_card = if let Some(smoothed) = smoothed_opt {
            let labels: Vec<String> = smoothed.freqs.iter().map(|&f| format_freq_label(f)).collect();
            let measured_f32: Vec<f32> = smoothed.spl_db.iter().map(|&v| v as f32).collect();
            let mid_ref = smoothed.mean_db_in_range(250.0, 2000.0);
            let target_f32: Vec<f32> = smoothed
                .freqs
                .iter()
                .map(|&f| (mid_ref + s.target_curve.offset_db(f)) as f32)
                .collect();
            let chart = LineChart::new("live_fr_chart")
                .label("Live-Frequenzgang (20 Hz – 20 kHz)")
                .labels(labels)
                .series_colored("Gemessen", measured_f32, accent_amber())
                .series_colored("Ziel", target_f32, accent_sky())
                .range(52.0, 96.0)
                .height(300.0)
                .max_x_labels(10)
                .format(|v| format!("{v:.1} dB"));
            card_box(k)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .child(section_title("Live-Frequenzgang (20 Hz – 20 kHz)", k))
                        .child(spacer())
                        .child(subtle_label(
                            "Räumlicher Mittelwert · EQ wird am Ende der Messung exakt berechnet",
                            k,
                        )),
                )
                .child(chart.build(k))
        } else {
            card_box(k)
                .h(300.0)
                .center()
                .gap(8.0)
                .child(
                    text("Warte auf erste Raum-Frames…")
                        .font(type_::TITLE)
                        .color(ink_primary()),
                )
                .child(subtle_label(
                    "Die Kurve erscheint automatisch, sobald genug akustische Energie erfasst wurde.",
                    k,
                ))
        };

        inner = inner.child(chart_card).child(actions);
    }

    inner
}

// ── Screen 3: Review (Ergebnis) ─────────────────────────────────────────────

fn build_step_review(s: &AppState, k: &Kit) -> El {
    let mut inner = col()
        .grow(1.0)
        .h_full()
        .shrink()
        .padding(20.0)
        .gap(14.0)
        .scroll(ScrollSpec { stick_bottom: false });

    if let Some(banner) = build_notice_banner(s, k) {
        inner = inner.child(banner);
    }

    let eq_is_on = s.apo_status.mode == ApoMode::RuneEq;
    let apo_ready = s.apo_status.installed && s.apo_status.writable;

    // Unified top control strip (Single A/B control + Zone + Target + Auto-Gain — zero duplicates!)
    let ab_seg = SegmentedControl::new(&["Bypass", "EQ Aktiv"], Some(if eq_is_on { 1 } else { 0 }))
        .key("ab_seg")
        .label("EQ An / Aus")
        .fit()
        .on_pick(|s: &mut AppState, idx, _| {
            let currently_on = s.apo_status.mode == ApoMode::RuneEq;
            if idx == 0 {
                if currently_on || s.apo_status.mode != ApoMode::Bypass {
                    s.bypass_apo();
                }
            } else if !currently_on {
                s.apply_to_apo();
            }
        })
        .build(k);

    let target_idx = TargetCurve::ALL
        .iter()
        .position(|&t| t == s.target_curve)
        .unwrap_or(0);
    let target_seg = SegmentedControl::new(&["Harman", "Studio", "Flat"], Some(target_idx))
        .key("review_target_seg")
        .label("Zielkurve")
        .fit()
        .on_pick(|s: &mut AppState, idx, _| {
            if let Some(&tc) = TargetCurve::ALL.get(idx) {
                s.target_curve = tc;
                s.recompute_and_live_apply();
                s.bump_content_rev();
            }
        })
        .build(k);

    let both_zones = s.listening_measurement.is_some() && s.room_measurement.is_some();

    let gain_text = if !s.auto_gain_match {
        "0.0 dB".to_string()
    } else if let Some(ref sol) = s.solution {
        format!("Bypass {:+.1} dB", sol.auto_gain.matched_bypass_preamp_db)
    } else {
        "Bereit".to_string()
    };

    let master_bar = row()
        .w_full()
        .px(16.0)
        .py(11.0)
        .gap(12.0)
        .items_center()
        .radius(12.0)
        .fill(bg_card())
        .border(
            1.0,
            if eq_is_on {
                accent_mint_border()
            } else {
                accent_amber_border()
            },
        )
        .child(glow_dot(if eq_is_on { accent_mint() } else { accent_amber() }))
        .child(ab_seg)
        .child(spacer())
        .child(
            Switch::new(s.auto_gain_match)
                .key("auto_gain_switch")
                .label("Auto-Gain")
                .on_toggle(|s: &mut AppState| s.toggle_auto_gain_match())
                .build(k),
        )
        .child(
            Badge::new(gain_text)
                .variant(if s.auto_gain_match {
                    BadgeVariant::Success
                } else {
                    BadgeVariant::Subtle
                })
                .build(k),
        );

    inner = inner.child(master_bar);

    if let (Some(smoothed), Some(sol)) = (s.review_smoothed_cached(), &s.solution) {
        let labels: Vec<String> = smoothed.freqs.iter().map(|&f| format_freq_label(f)).collect();
        let measured_f32: Vec<f32> = smoothed.spl_db.iter().map(|&v| v as f32).collect();
        let target_f32: Vec<f32> = sol.target_curve_db.iter().map(|&v| v as f32).collect();
        let predicted_f32: Vec<f32> = sol.predicted_db.iter().map(|&v| v as f32).collect();

        let reduction_pct = if sol.before_rms_db > 0.01 {
            ((1.0 - sol.after_rms_db / sol.before_rms_db) * 100.0).max(0.0)
        } else {
            0.0
        };

        let fr_chart = LineChart::new("fr_chart")
            .label("Raumkorrektur-Ergebnis (20 Hz – 20 kHz)")
            .labels(labels.clone())
            .series_colored("Gemessen", measured_f32, accent_amber())
            .series_colored("Ziel", target_f32, accent_sky())
            .series_colored("Korrigiert", predicted_f32, accent_mint())
            .range(52.0, 96.0)
            .height(290.0)
            .max_x_labels(10)
            .format(|v| format!("{v:.1} dB"))
            .hovered(s.fr_hover)
            .on_hover(|s: &mut AppState, i| s.fr_hover = i)
            .build(k);

        let mut chart_header = row()
            .w_full()
            .items_center()
            .gap(8.0)
            .child(section_title("Frequenzgang", k))
            .child(
                Badge::new(format!("Fehler -{:.0}%", reduction_pct))
                    .variant(BadgeVariant::Success)
                    .build(k),
            )
            .child(
                Badge::new(format!("Preamp {:+.1} dB", sol.preamp_db))
                    .variant(BadgeVariant::Neutral)
                    .build(k),
            )
            .child(spacer());

        if both_zones {
            let src_idx = match s.active_eq_source {
                ActiveEqSource::ListeningPosition => 0,
                ActiveEqSource::RoomScan => 1,
                ActiveEqSource::Combined => 2,
            };
            let src_seg = SegmentedControl::new(&["Hörpos.", "Raum", "Kombi"], Some(src_idx))
                .key("eq_source_seg")
                .label("EQ-Quelle")
                .fit()
                .on_pick(|s: &mut AppState, idx, _| {
                    let next = match idx {
                        0 => ActiveEqSource::ListeningPosition,
                        1 => ActiveEqSource::RoomScan,
                        _ => ActiveEqSource::Combined,
                    };
                    s.set_active_eq_source(next);
                })
                .build(k);
            chart_header = chart_header.child(src_seg);
        }

        chart_header = chart_header.child(target_seg);

        let mut chart_card = card_box(k).child(chart_header).child(fr_chart);
        if both_zones && s.active_eq_source == ActiveEqSource::Combined {
            chart_card = chart_card.child(subtle_label(
                format!(
                    "RMS {:.1} → {:.1} dB  ·  Kombi: 60% Raum-Bass (< 350 Hz) · 80% Hörpos. (> 600 Hz)",
                    sol.before_rms_db, sol.after_rms_db
                ),
                k,
            ));
        }

        inner = inner.child(chart_card);

        // Clean single Action Footer (Live SPL is permanently visible in the bottom dock!)
        let mut action_bar = row()
            .w_full()
            .gap(10.0)
            .items_center()
            .child(
                Button::new(if s.confirmed_permanent {
                    "Übernommen ✓"
                } else {
                    "Übernehmen & Speichern"
                })
                .variant(ButtonVariant::Contrast)
                .control_size(ControlSize::Large)
                .disabled(!apo_ready)
                .on_press(|s: &mut AppState| s.confirm_permanent())
                .build(k)
                .key("btn_confirm_permanent"),
            );

        if s.listening_measurement.is_some() && s.room_measurement.is_none() {
            action_bar = action_bar.child(
                Button::new("+ Raum-Scan ergänzen")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Regular)
                    .on_press(|s: &mut AppState| s.start_additional_zone(ScanZone::RoomScan))
                    .build(k)
                    .key("btn_add_room_scan"),
            );
        } else if s.room_measurement.is_some() && s.listening_measurement.is_none() {
            action_bar = action_bar.child(
                Button::new("+ Hörposition ergänzen")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Regular)
                    .on_press(|s: &mut AppState| {
                        s.start_additional_zone(ScanZone::ListeningPosition)
                    })
                    .build(k)
                    .key("btn_add_listen_scan"),
            );
        }

        action_bar = action_bar
            .child(spacer())
            .child(
                Button::new("Neu messen")
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Regular)
                    .on_press(|s: &mut AppState| {
                        s.step = WizardStep::Prepare;
                        s.bump_content_rev();
                    })
                    .build(k)
                    .key("btn_remeasure"),
            )
            .child(
                Button::new(if s.show_filter_details {
                    format!("Filter ausblenden ({})", sol.filters.len())
                } else {
                    format!("Filter anzeigen ({})", sol.filters.len())
                })
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut AppState| {
                    s.show_filter_details = !s.show_filter_details;
                    s.bump_content_rev();
                })
                .build(k)
                .key("btn_toggle_details"),
            );
        inner = inner.child(action_bar);

        if s.show_filter_details {
            let eq_f32: Vec<f32> = sol.eq_curve_db.iter().map(|&v| v as f32).collect();
            let eq_chart = LineChart::new("eq_curve_chart")
                .label("EQ-Filterkurve (dB)")
                .labels(labels)
                .series_colored("EQ Transfer", eq_f32, accent_violet())
                .range(-16.0, 8.0)
                .height(120.0)
                .max_x_labels(10)
                .format(|v| format!("{v:+.1} dB"))
                .hovered(s.eq_hover)
                .on_hover(|s: &mut AppState, i| s.eq_hover = i)
                .build(k);

            let mut filter_rows = col().w_full().gap(4.0);
            for (i, f) in sol.filters.iter().enumerate() {
                let idx = i;
                let gain_color = if f.gain_db > 0.0 {
                    accent_amber()
                } else {
                    accent_sky()
                };
                filter_rows = filter_rows.child(
                    row()
                        .w_full()
                        .px(10.0)
                        .py(5.0)
                        .gap(10.0)
                        .items_center()
                        .radius(7.0)
                        .fill(if i % 2 == 0 { bg_tile() } else { bg_card() })
                        .child(el().w(34.0).child(subtle_label(format!("F{}", i + 1), k)))
                        .child(
                            Badge::new(f.filter_type.apo_code())
                                .variant(match f.filter_type {
                                    FilterType::Peaking => BadgeVariant::Subtle,
                                    FilterType::LowShelf => BadgeVariant::Accent,
                                    FilterType::HighShelf => BadgeVariant::Success,
                                })
                                .build(k),
                        )
                        .child(
                            el().w(56.0).child(
                                Button::new(if f.enabled { "ON" } else { "OFF" })
                                    .variant(if f.enabled {
                                        ButtonVariant::Neutral
                                    } else {
                                        ButtonVariant::GhostMuted
                                    })
                                    .control_size(ControlSize::Mini)
                                    .on_press(move |s: &mut AppState| s.toggle_filter(idx))
                                    .build(k)
                                    .key(format!("flt_toggle_{i}")),
                            ),
                        )
                        .child(
                            el().w(90.0).child(
                                text(format!("{:.1} Hz", f.freq_hz))
                                    .font(k.ty.small.mono())
                                    .color(ink_body()),
                            ),
                        )
                        .child(
                            el().w(80.0).child(
                                text(format!("{:+.1} dB", f.gain_db))
                                    .font(k.ty.small_medium.mono())
                                    .color(gain_color),
                            ),
                        )
                        .child(
                            el().w(64.0).child(
                                text(format!("Q {:.2}", f.q))
                                    .font(k.ty.small.mono())
                                    .color(ink_muted()),
                            ),
                        ),
                );
            }

            inner = inner.child(
                card_box(k)
                    .child(section_title(
                        &format!("EQ-Filterkurve & Bänder ({})", sol.filters.len()),
                        k,
                    ))
                    .child(eq_chart)
                    .child(Divider::horizontal().build(k))
                    .child(filter_rows),
            );
        }
    }

    inner
}

// ── Screen 4: History (Verlauf) ─────────────────────────────────────────────

fn build_step_history(s: &AppState, k: &Kit) -> El {
    let apo_ready = s.apo_status.installed && s.apo_status.writable;
    let eq_is_on = s.apo_status.mode == ApoMode::RuneEq;
    let ab_active_idx = if eq_is_on { 1 } else { 0 };

    let active_summary = match s.apo_status.mode {
        ApoMode::RuneEq => {
            if let Some(entry) = s.active_history_entry() {
                let extra = if let Some(ref info) = s.apo_status.active_rune_eq {
                    format!(
                        "  ·  {} Filter  ·  Preamp {:+.1} dB",
                        info.filter_count, info.preamp_db
                    )
                } else {
                    String::new()
                };
                format!(
                    "{} ({}){extra}",
                    entry.eq_display_name(s.active_history_target),
                    entry.formatted_timestamp()
                )
            } else if let Some(ref info) = s.apo_status.active_rune_eq {
                format!(
                    "{}  ·  {} Filter  ·  Preamp {:+.1} dB",
                    info.name, info.filter_count, info.preamp_db
                )
            } else {
                "Silent Room EQ aktiv".into()
            }
        }
        ApoMode::Bypass => "Alle Equalizer-Filter deaktiviert (Bypass)".into(),
        ApoMode::PeaceEq => format!(
            "{} ({} Filter)",
            s.apo_status.mode_label(),
            s.apo_status.peace_filter_count
        ),
        ApoMode::Custom => format!("{} aktiv", s.apo_status.mode_label()),
        ApoMode::NotInstalled => s.apo_status.mode_label(),
    };

    let ab_seg = SegmentedControl::new(&["Bypass", "EQ Aktiv"], Some(ab_active_idx))
        .key("history_ab_seg")
        .label("EQ An / Aus")
        .fit()
        .on_pick(|s: &mut AppState, idx, _| {
            if idx == 0 {
                if s.apo_status.mode != ApoMode::Bypass {
                    s.bypass_from_history();
                }
            } else if s.apo_status.mode != ApoMode::RuneEq {
                if let Some(id) = s
                    .selected_history_id
                    .clone()
                    .or_else(|| s.active_history_id.clone())
                    .or_else(|| s.history_entries.first().map(|e| e.id.clone()))
                {
                    s.select_and_try_measurement(&id);
                }
            }
        })
        .build(k);

    let master_bar = row()
        .w_full()
        .px(16.0)
        .py(11.0)
        .gap(12.0)
        .items_center()
        .radius(12.0)
        .fill(bg_card())
        .border(
            1.0,
            if eq_is_on {
                accent_mint_border()
            } else {
                accent_amber_border()
            },
        )
        .child(glow_dot(if eq_is_on { accent_mint() } else { accent_amber() }))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .gap(2.0)
                .child(
                    text(if eq_is_on {
                        "Aktuell aktivierter Equalizer".to_string()
                    } else {
                        format!("{} Status", s.apo_status.backend_name)
                    })
                    .font(type_::LABEL)
                    .color(ink_primary()),
                )
                .child(subtle_label(active_summary, k)),
        )
        .child(ab_seg)
        .child(
            Switch::new(s.auto_gain_match)
                .key("history_auto_gain")
                .label("Auto-Gain")
                .on_toggle(|s: &mut AppState| s.toggle_auto_gain_match())
                .build(k),
        )
        .child(
            Button::new("Aktualisieren")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(|s: &mut AppState| s.sync_history_with_apo())
                .build(k)
                .key("btn_refresh_history"),
        );

    let mut top = col().w_full().gap(10.0);
    if let Some(banner) = build_notice_banner(s, k) {
        top = top.child(banner);
    }
    top = top.child(master_bar);

    // Left column: clickable saved MEASUREMENTS list
    let mut list_col = col()
        .w(320.0)
        .h_full()
        .shrink()
        .gap(8.0)
        .scroll(ScrollSpec { stick_bottom: false });

    list_col = list_col.child(
        row()
            .w_full()
            .px(4.0)
            .items_center()
            .child(subtle_label("Gespeicherte Messungen", k))
            .child(spacer())
            .child(subtle_label(
                format!("{} Messungen", s.history_entries.len()),
                k,
            )),
    );

    if s.history_entries.is_empty() {
        list_col = list_col.child(
            card_box(k)
                .center()
                .gap(8.0)
                .child(
                    text("Noch keine Messung gespeichert")
                        .font(type_::LABEL)
                        .color(ink_primary()),
                )
                .child(
                    subtle_label(
                        "Führe eine Messung durch — jede Messung erscheint hier und lässt sich mit allen 3 EQ-Profilen testen.",
                        k,
                    )
                    .w_full()
                    .wrap(),
                ),
        );
    } else {
        for entry in &s.history_entries {
            let is_active =
                eq_is_on && s.active_history_id.as_deref() == Some(entry.id.as_str());
            let is_selected = s.selected_history_id.as_deref() == Some(entry.id.as_str());
            let entry_id = entry.id.clone();

            let (fill_color, border_color) = if is_active {
                (bg_elevated(), accent_mint())
            } else if is_selected {
                (bg_elevated(), accent_sky())
            } else {
                (bg_card(), k.c.border_weak)
            };

            let mut title_row = row()
                .w_full()
                .items_center()
                .gap(7.0)
                .child(status_dot(if is_active {
                    accent_mint()
                } else if is_selected {
                    accent_sky()
                } else {
                    Color::srgba(0x94A3_B840)
                }))
                .child(
                    text(entry.name.clone())
                        .font(type_::LABEL)
                        .color(ink_primary())
                        .grow(1.0)
                        .shrink()
                        .truncate(),
                );

            if is_active {
                let short_tc = match s.active_history_target {
                    TargetCurve::HarmanRoom => "Harman",
                    TargetCurve::StudioHouse => "Studio",
                    TargetCurve::Flat => "Flat",
                };
                title_row = title_row.child(
                    Badge::new(format!("Aktiv · {short_tc}"))
                        .variant(BadgeVariant::Success)
                        .build(k),
                );
            }

            let sub_meta = match &entry.calibration_used {
                Some(cal) => format!("{}  ·  {}", entry.formatted_timestamp(), cal),
                None => format!(
                    "{}  ·  {} Hz",
                    entry.formatted_timestamp(),
                    entry.sample_rate
                ),
            };

            let card = col()
                .w_full()
                .padding(13.0)
                .gap(4.0)
                .radius(10.0)
                .fill(fill_color)
                .border(if is_active || is_selected { 1.3 } else { 1.0 }, border_color)
                .hover(bg_elevated())
                .on_press(move |s: &mut AppState| s.select_and_try_measurement(&entry_id))
                .child(title_row)
                .child(subtle_label(sub_meta, k).truncate());

            list_col = list_col.child(card);
        }
    }

    // Right column: selected Measurement detail + 3 EQ Profile Switcher (Harman / Studio / Flat)
    let detail_col = if let Some(entry) = s.selected_history_entry() {
        let is_active_pair = eq_is_on
            && s.active_history_id.as_deref() == Some(entry.id.as_str())
            && s.active_history_target == s.history_target_curve;
        let entry_id_del = entry.id.clone();

        let target_idx = TargetCurve::ALL
            .iter()
            .position(|&t| t == s.history_target_curve)
            .unwrap_or(0);
        let profile_seg = SegmentedControl::new(
            &["Harman Room", "Studio House", "Flat (0 dB)"],
            Some(target_idx),
        )
        .key("history_target_seg")
        .label("Equalizer-Profil")
        .fit()
        .on_pick(|s: &mut AppState, idx, _| {
            if let Some(&tc) = TargetCurve::ALL.get(idx) {
                s.set_history_target_curve(tc);
            }
        })
        .build(k);

        let mut header_actions = row().gap(8.0).items_center();
        if !is_active_pair {
            header_actions = header_actions.child(
                Button::new("Aktivieren")
                    .variant(ButtonVariant::Contrast)
                    .control_size(ControlSize::Regular)
                    .disabled(!apo_ready)
                    .on_press(|s: &mut AppState| s.apply_selected_history_to_apo())
                    .build(k)
                    .key("btn_history_apply"),
            );
        }
        header_actions = header_actions.child(
            Button::new("Löschen")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .on_press(move |s: &mut AppState| s.delete_history_entry(&entry_id_del))
                .build(k)
                .key("btn_history_delete"),
        );

        let mut detail_stack = col()
            .grow(1.0)
            .h_full()
            .shrink()
            .gap(12.0)
            .scroll(ScrollSpec { stick_bottom: false });

        let status_badge = Badge::new(if is_active_pair {
            format!("Aktiv in {}", s.apo_status.backend_name)
        } else {
            "Vorschau".into()
        })
        .variant(if is_active_pair {
            BadgeVariant::Success
        } else {
            BadgeVariant::Subtle
        })
        .build(k);

        detail_stack = detail_stack.child(
            card_box(k)
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(10.0)
                        .child(
                            col()
                                .grow(1.0)
                                .shrink()
                                .gap(2.0)
                                .child(
                                    text(entry.name.clone())
                                        .font(type_::TITLE)
                                        .color(ink_primary()),
                                )
                                .child(subtle_label(
                                    format!(
                                        "{}  ·  {}",
                                        entry.formatted_timestamp(),
                                        entry.file_path.display()
                                    ),
                                    k,
                                )),
                        )
                        .child(header_actions),
                )
                .child(
                    row()
                        .w_full()
                        .items_center()
                        .gap(10.0)
                        .child(subtle_label("Equalizer-Profil:", k))
                        .child(profile_seg)
                        .child(spacer())
                        .child(status_badge),
                ),
        );

        if let (Some(smoothed), Some(sol)) = (s.history_smoothed_cached(), &s.history_solution) {
            let labels: Vec<String> = smoothed
                .freqs
                .iter()
                .map(|&f| format_freq_label(f))
                .collect();
            let measured_f32: Vec<f32> = smoothed.spl_db.iter().map(|&v| v as f32).collect();
            let reduction_pct = if sol.before_rms_db > 0.01 {
                ((1.0 - sol.after_rms_db / sol.before_rms_db) * 100.0).max(0.0)
            } else {
                0.0
            };
            let target_f32: Vec<f32> = sol.target_curve_db.iter().map(|&v| v as f32).collect();
            let pred_f32: Vec<f32> = sol.predicted_db.iter().map(|&v| v as f32).collect();
            let fr_chart = LineChart::new("history_fr_chart")
                .label("Frequenzgang (20 Hz – 20 kHz)")
                .labels(labels.clone())
                .series_colored("Gemessen", measured_f32, accent_amber())
                .series_colored("Ziel", target_f32, accent_sky())
                .series_colored("Korrigiert", pred_f32, accent_mint())
                .range(52.0, 96.0)
                .height(235.0)
                .max_x_labels(10)
                .format(|v| format!("{v:.1} dB"))
                .hovered(s.history_fr_hover)
                .on_hover(|s: &mut AppState, i| s.history_fr_hover = i)
                .build(k);

            detail_stack = detail_stack.child(
                card_box(k)
                    .child(
                        row()
                            .w_full()
                            .items_center()
                            .gap(8.0)
                            .child(section_title(
                                &format!(
                                    "Frequenzgang — {}",
                                    s.history_target_curve.label()
                                ),
                                k,
                            ))
                            .child(
                                Badge::new(format!("Fehler -{:.0}%", reduction_pct))
                                    .variant(BadgeVariant::Success)
                                    .build(k),
                            )
                            .child(
                                Badge::new(format!(
                                    "RMS {:.1} → {:.1} dB",
                                    sol.before_rms_db, sol.after_rms_db
                                ))
                                .variant(BadgeVariant::Subtle)
                                .build(k),
                            )
                            .child(
                                Badge::new(format!("Preamp {:+.1} dB", sol.preamp_db))
                                    .variant(BadgeVariant::Neutral)
                                    .build(k),
                            )
                            .child(spacer())
                            .child(
                                Button::new(if s.show_history_filters {
                                    format!("Filter ausblenden ({})", sol.filters.len())
                                } else {
                                    format!("Filter anzeigen ({})", sol.filters.len())
                                })
                                .variant(ButtonVariant::Outline)
                                .control_size(ControlSize::Small)
                                .on_press(|s: &mut AppState| {
                                    s.show_history_filters = !s.show_history_filters;
                                    s.bump_content_rev();
                                })
                                .build(k)
                                .key("btn_history_toggle_filters"),
                            ),
                    )
                    .child(fr_chart),
            );

            if s.show_history_filters {
                let eq_curve: Vec<f32> = sol.eq_curve_db.iter().map(|&v| v as f32).collect();
                let eq_chart = LineChart::new("history_eq_chart")
                    .label("EQ-Filterkurve (dB)")
                    .labels(labels)
                    .series_colored("EQ Transfer", eq_curve, accent_violet())
                    .range(-16.0, 8.0)
                    .height(130.0)
                    .max_x_labels(10)
                    .format(|v| format!("{v:+.1} dB"))
                    .hovered(s.history_eq_hover)
                    .on_hover(|s: &mut AppState, i| s.history_eq_hover = i)
                    .build(k);

                let mut filter_rows = col().w_full().gap(4.0);
                for (i, f) in sol.filters.iter().enumerate() {
                    let gain_color = if f.gain_db > 0.0 {
                        accent_amber()
                    } else {
                        accent_sky()
                    };
                    filter_rows = filter_rows.child(
                        row()
                            .w_full()
                            .px(10.0)
                            .py(5.0)
                            .gap(10.0)
                            .items_center()
                            .radius(7.0)
                            .fill(if i % 2 == 0 { bg_tile() } else { bg_card() })
                            .child(el().w(34.0).child(subtle_label(format!("F{}", i + 1), k)))
                            .child(
                                Badge::new(f.filter_type.apo_code())
                                    .variant(match f.filter_type {
                                        FilterType::Peaking => BadgeVariant::Subtle,
                                        FilterType::LowShelf => BadgeVariant::Accent,
                                        FilterType::HighShelf => BadgeVariant::Success,
                                    })
                                    .build(k),
                            )
                            .child(
                                Badge::new(if f.enabled { "ON" } else { "OFF" })
                                    .variant(if f.enabled {
                                        BadgeVariant::Neutral
                                    } else {
                                        BadgeVariant::Subtle
                                    })
                                    .build(k),
                            )
                            .child(
                                el().w(90.0).child(
                                    text(format!("{:.1} Hz", f.freq_hz))
                                        .font(k.ty.small.mono())
                                        .color(ink_body()),
                                ),
                            )
                            .child(
                                el().w(80.0).child(
                                    text(format!("{:+.1} dB", f.gain_db))
                                        .font(k.ty.small_medium.mono())
                                        .color(gain_color),
                                ),
                            )
                            .child(
                                el().w(64.0).child(
                                    text(format!("Q {:.2}", f.q))
                                        .font(k.ty.small.mono())
                                        .color(ink_muted()),
                                ),
                            ),
                    );
                }

                detail_stack = detail_stack.child(
                    card_box(k)
                        .child(section_title(
                            &format!("EQ-Filterkurve & Bänder ({})", sol.filters.len()),
                            k,
                        ))
                        .child(eq_chart)
                        .child(Divider::horizontal().build(k))
                        .child(filter_rows),
                );
            }
        }

        detail_stack
    } else {
        col().grow(1.0).h_full().shrink().child(
            card_box(k)
                .h(240.0)
                .center()
                .gap(6.0)
                .child(
                    text("Keine Messung ausgewählt")
                        .font(type_::TITLE)
                        .color(ink_primary()),
                )
                .child(subtle_label(
                    "Wähle links eine Messung aus, um zwischen Harman, Studio und Flat zu wechseln.",
                    k,
                )),
        )
    };

    col()
        .grow(1.0)
        .h_full()
        .shrink()
        .padding(20.0)
        .gap(12.0)
        .child(top)
        .child(
            row()
                .w_full()
                .grow(1.0)
                .shrink()
                .gap(14.0)
                .child(list_col)
                .child(detail_col),
        )
}

// ── Always-On ISO 1996 / DIN 15905-5 Studio SPL Footer Dock ─────────────────

fn format_mm_ss(total_sec: u32) -> String {
    let mins = total_sec / 60;
    let secs = total_sec % 60;
    format!("{mins:02}:{secs:02}")
}

fn build_spl_footer_dock(s: &AppState, k: &Kit) -> El {
    let spl = s.live_spl.unwrap_or(LiveSplReading {
        rms_dbfs: -90.0,
        peak_dbfs: -90.0,
        dba_fast: 20.0,
        dbb_fast: 20.0,
        dbc_fast: 20.0,
        dba_slow: 20.0,
        dbb_slow: 20.0,
        dbc_slow: 20.0,
        laeq_short: 20.0,
        lbeq_short: 20.0,
        lceq_short: 20.0,
        laeq_long: 20.0,
        lbeq_long: 20.0,
        lceq_long: 20.0,
        lc_peak: 20.0,
        elapsed_sec: 0,
    });
    let live_on = s.live_meter_active || s.level_check_running;

    // Compact horizontal RMS LED bar
    let seg_count = 16usize;
    let rms_norm = ((spl.rms_dbfs + 65.0) / 65.0).clamp(0.0, 1.0);
    let lit_count = (rms_norm * seg_count as f32).round() as usize;
    let mut led_bar = row().w(84.0).gap(2.0).items_center();
    for i in 0..seg_count {
        let db = -65.0 + (i as f32 / (seg_count - 1) as f32) * 65.0;
        let color = if live_on && i < lit_count {
            if db > -6.0 {
                accent_coral()
            } else if db > -18.0 {
                accent_amber()
            } else {
                accent_mint()
            }
        } else {
            Color::srgba(0x94A3_B818)
        };
        led_bar = led_bar.child(el().grow(1.0).h(6.0).radius(1.5).fill(color));
    }

    let pair_chip = |tag: &'static str, fast_val: f32, slow_val: f32, color: Color| {
        row()
            .px(9.0)
            .py(4.0)
            .gap(6.0)
            .items_center()
            .radius(6.0)
            .fill(bg_tile())
            .border(1.0, k.c.border_weak)
            .child(text(tag).font(k.ty.small_medium).color(color))
            .child(subtle_label("K", k))
            .child(
                text(format!("{fast_val:.1}"))
                    .font(k.ty.small_medium.mono())
                    .color(ink_primary()),
            )
            .child(subtle_label("· L", k))
            .child(
                text(format!("{slow_val:.1}"))
                    .font(k.ty.small.mono())
                    .color(ink_body()),
            )
    };

    let (din_label, din_variant) = if spl.laeq_long >= 99.0 || spl.lc_peak >= 135.0 {
        ("DIN-Limit!", BadgeVariant::Danger)
    } else if spl.laeq_long >= 95.0 {
        ("Club-Limit", BadgeVariant::Warning)
    } else if spl.laeq_long >= 85.0 {
        ("Laut (>85)", BadgeVariant::Neutral)
    } else {
        ("DIN OK", BadgeVariant::Success)
    };

    let compact_bar = row()
        .w_full()
        .h(46.0)
        .px(16.0)
        .gap(8.0)
        .items_center()
        .fill(bg_titlebar())
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(status_dot(if live_on { accent_mint() } else { accent_amber() }))
        .child(
            text(if live_on { "SPL Live" } else { "SPL Pause" })
                .font(k.ty.small_medium)
                .color(ink_primary()),
        )
        .child(led_bar)
        .child(pair_chip("dB(A)", spl.dba_fast, spl.dba_slow, accent_mint()))
        .child(pair_chip("dB(B)", spl.dbb_fast, spl.dbb_slow, accent_sky()))
        .child(pair_chip("dB(C)", spl.dbc_fast, spl.dbc_slow, accent_violet()))
        .child(
            row()
                .px(9.0)
                .py(4.0)
                .gap(6.0)
                .items_center()
                .radius(6.0)
                .fill(bg_tile())
                .border(1.0, k.c.border_weak)
                .child(subtle_label("LAeq", k))
                .child(
                    text(format!("{:.1}", spl.laeq_long))
                        .font(k.ty.small_medium.mono())
                        .color(accent_mint()),
                )
                .child(subtle_label("· LCpk", k))
                .child(
                    text(format!("{:.1}", spl.lc_peak))
                        .font(k.ty.small.mono())
                        .color(accent_amber()),
                ),
        )
        .child(spacer())
        .child(Badge::new(din_label).variant(din_variant).build(k))
        .child(
            Button::new(if s.show_spl_iso_panel {
                "ISO / Club ▾"
            } else {
                "ISO / Club ▴"
            })
            .variant(if s.show_spl_iso_panel {
                ButtonVariant::Neutral
            } else {
                ButtonVariant::Outline
            })
            .control_size(ControlSize::Mini)
            .on_press(|s: &mut AppState| {
                s.show_spl_iso_panel = !s.show_spl_iso_panel;
                s.bump_content_rev();
            })
            .build(k)
            .key("btn_toggle_iso_spl"),
        )
        .child(
            Button::new("Reset")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Mini)
                .on_press(|s: &mut AppState| s.reset_spl_integrator())
                .build(k)
                .key("btn_reset_spl"),
        );

    if !s.show_spl_iso_panel {
        return compact_bar;
    }

    let col_hdr = |label: &'static str, w: f32| {
        el().w(w).child(subtle_label(label, k))
    };

    let iso_row = |name: &'static str,
                   color: Color,
                   fast: f32,
                   slow: f32,
                   leq_s: f32,
                   leq_l: f32,
                   alt: bool| {
        row()
            .w_full()
            .px(10.0)
            .py(5.0)
            .gap(12.0)
            .items_center()
            .radius(6.0)
            .fill(if alt { bg_tile() } else { bg_card() })
            .child(el().w(74.0).child(text(name).font(k.ty.small_medium).color(color)))
            .child(
                el().w(120.0).child(
                    text(format!("{fast:.1} dB"))
                        .font(k.ty.small_medium.mono())
                        .color(ink_primary()),
                ),
            )
            .child(
                el().w(120.0).child(
                    text(format!("{slow:.1} dB"))
                        .font(k.ty.small_medium.mono())
                        .color(ink_body()),
                ),
            )
            .child(
                el().w(130.0).child(
                    text(format!("{leq_s:.1} dB"))
                        .font(k.ty.small_medium.mono())
                        .color(color),
                ),
            )
            .child(
                el().w(160.0).child(
                    text(format!("{leq_l:.1} dB"))
                        .font(k.ty.small_medium.mono())
                        .color(color),
                ),
            )
    };

    let iso_panel = col()
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .fill(bg_card())
        .border_sides([1.0, 0.0, 0.0, 0.0], k.c.border_weak)
        .child(
            row()
                .w_full()
                .items_center()
                .gap(10.0)
                .child(section_title("ISO 1996 / DIN 15905-5 Club-Schallpegelmesser", k))
                .child(
                    Badge::new(if s.active_calibration().is_some() {
                        "UMIK-1 Kalibriert"
                    } else {
                        "Unkalibriert"
                    })
                    .variant(if s.active_calibration().is_some() {
                        BadgeVariant::Subtle
                    } else {
                        BadgeVariant::Warning
                    })
                    .build(k),
                )
                .child(spacer())
                .child(subtle_label(
                    format!(
                        "Messzeit {}  ·  RMS {:.1} dBFS  ·  Peak {:.1} dBFS  ·  LCpeak {:.1} dB (DIN Limit 135 dB)",
                        format_mm_ss(spl.elapsed_sec),
                        spl.rms_dbfs,
                        spl.peak_dbfs,
                        spl.lc_peak
                    ),
                    k,
                )),
        )
        .child(
            row()
                .w_full()
                .px(10.0)
                .gap(12.0)
                .child(col_hdr("Bewertung", 74.0))
                .child(col_hdr("Kurz (Fast 125ms)", 120.0))
                .child(col_hdr("Lang (Slow 1s)", 120.0))
                .child(col_hdr("Leq Kurz (15s)", 130.0))
                .child(col_hdr("Leq Lang (30m DIN)", 160.0))
                .child(spacer())
                .child(subtle_label("DIN 15905-5 Club-Grenzwert: 99 dB(A) LAeq,30min", k)),
        )
        .child(iso_row(
            "dB(A)",
            accent_mint(),
            spl.dba_fast,
            spl.dba_slow,
            spl.laeq_short,
            spl.laeq_long,
            true,
        ))
        .child(iso_row(
            "dB(B)",
            accent_sky(),
            spl.dbb_fast,
            spl.dbb_slow,
            spl.lbeq_short,
            spl.lbeq_long,
            false,
        ))
        .child(iso_row(
            "dB(C)",
            accent_violet(),
            spl.dbc_fast,
            spl.dbc_slow,
            spl.lceq_short,
            spl.lceq_long,
            true,
        ));

    col().w_full().child(iso_panel).child(compact_bar)
}

// ── Settings Drawer ─────────────────────────────────────────────────────────

fn build_settings_drawer(s: &AppState, k: &Kit, layer: &mut Vec<El>) -> El {
    let cal_names: Vec<String> = if s.calibrations.is_empty() {
        vec!["Keine UMIK-1 Datei gefunden".into()]
    } else {
        s.calibrations.iter().map(|c| c.display_name.clone()).collect()
    };
    let current_cal_name = s
        .active_calibration()
        .map(|c| c.display_name.as_str())
        .or_else(|| cal_names.first().map(|s| s.as_str()));

    let cal_select_el = Select::new("cal_select", &cal_names)
        .appearance(SelectAppearance::Field)
        .fill()
        .current(current_cal_name)
        .open_state(&s.cal_select, |s: &mut AppState| &mut s.cal_select)
        .on_choose(|s: &mut AppState, val: &str, _: &mut Tx| {
            if let Some(idx) = s.calibrations.iter().position(|c| c.display_name == val) {
                s.selected_cal_idx = Some(idx);
                s.restart_live_meter_if_idle();
                s.bump_content_rev();
            }
        })
        .build(k, layer)
        .label("UMIK-1 Kalibrierdatei");

    let input_opts: Vec<String> = if s.devices.inputs.is_empty() {
        vec!["Keine Eingabegeräte".into()]
    } else {
        s.devices.inputs.clone()
    };
    let input_select_el = Select::new("input_select", &input_opts)
        .appearance(SelectAppearance::Field)
        .fill()
        .current(s.selected_input.as_deref())
        .open_state(&s.input_select, |s: &mut AppState| &mut s.input_select)
        .on_choose(|s: &mut AppState, val: &str, _: &mut Tx| {
            s.selected_input = Some(val.to_owned());
            s.restart_live_meter_if_idle();
            s.bump_content_rev();
        })
        .build(k, layer)
        .label("Mikrofon");

    let output_opts: Vec<String> = if s.devices.outputs.is_empty() {
        vec!["Keine Ausgabegeräte".into()]
    } else {
        s.devices.outputs.clone()
    };
    let output_select_el = Select::new("output_select", &output_opts)
        .appearance(SelectAppearance::Field)
        .fill()
        .current(s.selected_output.as_deref())
        .open_state(&s.output_select, |s: &mut AppState| &mut s.output_select)
        .on_choose(|s: &mut AppState, val: &str, _: &mut Tx| {
            s.selected_output = Some(val.to_owned());
            s.bump_content_rev();
        })
        .build(k, layer)
        .label("Ausgabegerät");

    let ch_idx = OutputChannelMode::ALL
        .iter()
        .position(|&m| m == s.channel_mode)
        .unwrap_or(0);
    let ch_labels: Vec<&str> = OutputChannelMode::ALL.iter().map(|m| m.label()).collect();
    let ch_seg = SegmentedControl::new(&ch_labels, Some(ch_idx))
        .key("channel_seg")
        .label("Ausgangskanal")
        .width(None)
        .on_pick(|s: &mut AppState, idx, _| {
            if let Some(&mode) = OutputChannelMode::ALL.get(idx) {
                s.channel_mode = mode;
                s.bump_content_rev();
            }
        })
        .build(k);

    let dur_seg = SegmentedControl::new(&DURATION_LABELS, Some(s.duration_idx))
        .key("dur_seg")
        .label("Sweep-Dauer")
        .fit()
        .on_pick(|s: &mut AppState, idx, _| {
            s.duration_idx = idx.min(DURATIONS.len() - 1);
            s.bump_content_rev();
        })
        .build(k);

    let lvl_seg = SegmentedControl::new(&LEVEL_LABELS, Some(s.level_idx))
        .key("lvl_seg")
        .label("Pegel")
        .fit()
        .on_pick(|s: &mut AppState, idx, _| {
            s.level_idx = idx.min(LEVELS.len() - 1);
            s.bump_content_rev();
        })
        .build(k);

    let range_idx = match s.freq_preset {
        FreqRangePreset::BassSchroeder => 0,
        FreqRangePreset::FullRange => 1,
    };
    let range_seg = SegmentedControl::new(&["Bass (24–500 Hz)", "Full Range"], Some(range_idx))
        .key("range_seg")
        .label("Frequenzbereich")
        .width(None)
        .on_pick(|s: &mut AppState, idx, _| {
            s.freq_preset = if idx == 0 {
                FreqRangePreset::BassSchroeder
            } else {
                FreqRangePreset::FullRange
            };
            s.recompute_and_live_apply();
            s.bump_content_rev();
        })
        .build(k);

    let smooth_idx = SmoothingMode::ALL
        .iter()
        .position(|&m| m == s.smoothing)
        .unwrap_or(0);
    let smooth_seg = SegmentedControl::new(&["VAR", "1/12", "1/6", "1/3", "Raw"], Some(smooth_idx))
        .key("smooth_seg")
        .label("Glättung")
        .width(None)
        .on_pick(|s: &mut AppState, idx, _| {
            if let Some(&m) = SmoothingMode::ALL.get(idx) {
                s.smoothing = m;
                s.recompute_and_live_apply();
                s.bump_content_rev();
            }
        })
        .build(k);

    let bands_slider = Slider::new("bands_slider", s.profile.max_bands as f32)
        .range(4.0..=20.0)
        .step(1.0)
        .label(format!("EQ-Bänder: {}", s.profile.max_bands))
        .fill()
        .on_change(|s: &mut AppState, val, _done| {
            let new_bands = (val.round() as usize).clamp(4, 20);
            if new_bands != s.profile.max_bands {
                s.profile.max_bands = new_bands;
                s.recompute_and_live_apply();
                s.bump_content_rev();
            }
        })
        .build(k);

    let boost_slider = Slider::new("boost_slider", s.profile.max_boost_db as f32)
        .range(0.0..=6.0)
        .step(0.5)
        .label(format!("Max Boost: +{:.1} dB", s.profile.max_boost_db))
        .fill()
        .on_change(|s: &mut AppState, val, _done| {
            let rounded = ((val as f64) * 2.0).round() / 2.0;
            if (rounded - s.profile.max_boost_db).abs() > 1e-4 {
                s.profile.max_boost_db = rounded.clamp(0.0, 6.0);
                s.recompute_and_live_apply();
                s.bump_content_rev();
            }
        })
        .build(k);

    col()
        .w(340.0)
        .h_full()
        .shrink()
        .padding(18.0)
        .gap(14.0)
        .fill(bg_titlebar())
        .border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(
            row()
                .w_full()
                .items_center()
                .child(text("Einstellungen").font(type_::TITLE).color(ink_primary()))
                .child(spacer())
                .child(
                    Button::new("Schließen")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut AppState| {
                            s.show_settings = false;
                            s.bump_content_rev();
                        })
                        .build(k)
                        .key("btn_close_settings"),
                ),
        )
        .child(Divider::horizontal().build(k))
        .child(
            row()
                .w_full()
                .items_center()
                .child(section_title("Audio & Mikrofon", k))
                .child(spacer())
                .child(
                    Button::new("Aktualisieren")
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(|s: &mut AppState| s.refresh_devices())
                        .build(k)
                        .key("btn_refresh_devs"),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(subtle_label("UMIK-1 Kalibrierdatei", k))
                .child(cal_select_el),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(subtle_label("Mikrofon (Eingang)", k))
                .child(input_select_el),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(subtle_label("Ausgabegerät", k))
                .child(output_select_el),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(subtle_label("Kanal", k))
                .child(ch_seg),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(col().gap(4.0).child(subtle_label("Sweep", k)).child(dur_seg))
                .child(col().gap(4.0).child(subtle_label("Pegel", k)).child(lvl_seg)),
        )
        .child(Divider::horizontal().build(k))
        .child(section_title("EQ-Optimierer", k))
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(subtle_label("Frequenzbereich", k))
                .child(range_seg),
        )
        .child(bands_slider)
        .child(boost_slider)
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(subtle_label("Glättung", k))
                .child(smooth_seg),
        )
        .child(Divider::horizontal().build(k))
        .child(section_title(&format!("{} & Wartung", s.apo_status.backend_name), k))
        .child(
            subtle_label(
                format!(
                    "Status: {} ({} {} erkannt)",
                    s.apo_status.mode_label(),
                    s.apo_status.peace_filter_count,
                    if cfg!(target_os = "macos") {
                        "SoundSource-Filter"
                    } else {
                        "Peace-Filter"
                    }
                ),
                k,
            )
            .w_full()
            .wrap(),
        )
        .child(
            Button::new(s.apo.restore_label())
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .disabled(
                    !s.apo_status.installed
                        || !s.apo_status.writable
                        || (!s.apo_status.has_backup && !s.apo_status.has_peace),
                )
                .on_press(|s: &mut AppState| s.restore_apo())
                .build(k)
                .key("btn_restore_peace"),
        )
        .child(
            Button::new("Alles zurücksetzen")
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Regular)
                .on_press(|s: &mut AppState| s.reset_all())
                .build(k)
                .key("btn_reset_drawer"),
        )
}

// ── Root View ───────────────────────────────────────────────────────────────

pub fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    let k = studio_kit();
    let mut layer: Vec<El> = Vec::new();

    let titlebar = build_titlebar(s, cx, k);
    let main_view = if s.step == WizardStep::Measuring || s.level_check_running {
        match s.step {
            WizardStep::Prepare => build_step_prepare(s, k),
            WizardStep::Measuring => build_step_measuring(s, k),
            WizardStep::Review => build_step_review(s, k),
            WizardStep::History => build_step_history(s, k),
        }
    } else {
        let main_version = (
            (
                s.content_rev,
                s.step as u8,
                s.selected_scan_zone as u8,
                s.show_filter_details,
                s.show_history_filters,
                s.confirmed_permanent,
                s.auto_gain_match,
            ),
            (
                s.fr_hover,
                s.eq_hover,
                s.history_fr_hover,
                s.history_eq_hover,
                s.level_check_has_result,
                s.show_settings,
                s.notice.is_some(),
            ),
        );
        memo("main_view_content", main_version, || match s.step {
            WizardStep::Prepare => build_step_prepare(s, k),
            WizardStep::Measuring => build_step_measuring(s, k),
            WizardStep::Review => build_step_review(s, k),
            WizardStep::History => build_step_history(s, k),
        })
    };

    let mut middle = row().w_full().grow(1.0).shrink().child(main_view);
    if s.show_settings {
        let drawer = build_settings_drawer(s, k, &mut layer);
        middle = middle.child(drawer);
    }

    let spl_dock = build_spl_footer_dock(s, k);

    let body = col()
        .w_full()
        .h_full()
        .fill(k.c.bg_base)
        .child(titlebar)
        .child(middle)
        .child(spl_dock);

    root(body, layer)
}
