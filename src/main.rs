#![cfg_attr(
    all(target_os = "windows", not(debug_assertions), not(feature = "tooling")),
    windows_subsystem = "windows"
)]

mod apo;
mod audio;
mod calibration;
mod dsp;
mod eq;
mod history;
mod soundsource;
mod ui;
mod ui_view;

#[cfg(target_os = "macos")]
const WINDOW_TITLE: &str = "Silent Room EQ — UMIK-1 & SoundSource";
#[cfg(not(target_os = "macos"))]
const WINDOW_TITLE: &str = "Silent Room EQ — UMIK-1 & Equalizer APO";

use rune::{App, AppSpec, Titlebar, Tx};
use ui::{AppState, TITLEBAR_HEIGHT, WizardStep, view};

fn main() {
    let mut spec = AppSpec::new(
        WINDOW_TITLE,
        (1220.0, 800.0),
        AppState::new,
        view,
    );
    spec.scenes = &[
        ("prepare", |s: &mut AppState| {
            s.ensure_devices_loaded_sync();
            s.step = WizardStep::Prepare;
            s.show_settings = false;
            s.bump_content_rev();
        }),
        ("level_check", |s: &mut AppState| {
            s.ensure_devices_loaded_sync();
            s.load_demo_level_check_scene();
            s.show_settings = false;
            s.bump_content_rev();
        }),
        ("measuring", |s: &mut AppState| {
            s.ensure_devices_loaded_sync();
            s.load_demo_measuring_scene();
            s.show_settings = false;
            s.bump_content_rev();
        }),
        ("demo", |s: &mut AppState| {
            s.ensure_devices_loaded_sync();
            s.run_simulated_measurement();
            s.show_settings = false;
            s.bump_content_rev();
        }),
        ("demo_settings", |s: &mut AppState| {
            s.ensure_devices_loaded_sync();
            s.run_simulated_measurement();
            s.show_settings = true;
            s.bump_content_rev();
        }),
        ("history", |s: &mut AppState| {
            s.ensure_devices_loaded_sync();
            s.open_history();
            s.show_settings = false;
            s.bump_content_rev();
        }),
        ("iso_spl", |s: &mut AppState| {
            s.ensure_devices_loaded_sync();
            s.run_simulated_measurement();
            s.live_meter_active = true;
            s.show_spl_iso_panel = true;
            s.show_settings = false;
            s.bump_content_rev();
        }),
    ];
    spec.setup = Some(|s: &mut AppState, waker| {
        s.waker = Some(waker);
        s.start_background_init();
    });
    spec.poll = Some(|s: &mut AppState, _, _tx: &mut Tx| s.poll_measurement());

    App::new(spec)
        .titlebar(Titlebar::new(TITLEBAR_HEIGHT))
        .run();
}
