#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod audit;
mod autostart;
mod capture;
mod clipboard;
mod codec;
mod controls;
mod files;
mod host_session;
mod input;
#[cfg(target_os = "macos")]
mod macos;
mod net;
mod service;
mod tray;
mod ui;
mod updater;
#[cfg(target_os = "macos")]
mod vt_encoder;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use rdesk_core::config::{default_data_dir, load_config, load_or_create_identity};
use rdesk_core::crypto::generate_otp;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

use crate::net::{spawn_network_engine_with_mode, HostEvent, ViewerEvent};
use crate::ui::RdeskApp;

pub const LOGO_PNG_BYTES: &[u8] = include_bytes!("../../../assets/deskcontrol-logo.png");

#[derive(Debug, Parser)]
#[command(name = "deskcontrol", about = "DeskControl encrypted remote desktop")]
struct CliArgs {
    #[arg(long)]
    relay: Option<String>,
    #[arg(long)]
    connect: Option<String>,
    #[arg(long)]
    service: bool,
    #[arg(long)]
    host_agent: bool,
    #[arg(long)]
    install_service: bool,
    #[arg(long)]
    uninstall_service: bool,
    #[arg(long)]
    sync_dir: Option<PathBuf>,
    /// Start hidden in the tray (Windows); used by autostart.
    #[arg(long)]
    background: bool,
    /// Turn "start at sign-in" on or off and exit (used by the installer).
    #[arg(long, value_name = "on|off")]
    set_autostart: Option<String>,
}

fn load_app_icon() -> Option<eframe::egui::IconData> {
    let img = image::load_from_memory(LOGO_PNG_BYTES).ok()?.to_rgba8();
    let (width, height) = img.dimensions();
    Some(eframe::egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

/// Opens `<data dir>/logs/<name>.log` for appending, rotating it to `.old.log`
/// once it passes 5 MB. Release builds have no console, so without this file
/// there is no way to diagnose connection problems on a user's machine.
fn open_log_file(service_mode: bool, name: &str) -> Option<std::fs::File> {
    let dir = default_data_dir(service_mode).join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{name}.log"));
    if std::fs::metadata(&path).map(|m| m.len() > 5 * 1024 * 1024).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join(format!("{name}.old.log")));
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()
}

fn init_logging(args: &CliArgs) {
    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let (service_mode, name) = if args.service {
        (true, "service")
    } else if args.host_agent {
        (true, "host-agent")
    } else {
        (false, "rdesk")
    };
    match open_log_file(service_mode, name) {
        Some(file) => tracing_subscriber::fmt()
            .with_env_filter(filter())
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init(),
        None => tracing_subscriber::fmt().with_env_filter(filter()).init(),
    }
    tracing::info!(
        "DeskControl v{} starting ({})",
        env!("CARGO_PKG_VERSION"),
        name
    );
}

/// When the Windows service is installed it hosts this PC with the identity in
/// C:\ProgramData\rdesk, and the GUI only shows the ID. If the two identities
/// differ, the GUI would display an ID that is never registered with the relay,
/// so adopt the service's identity (keeping a backup of the old one).
#[cfg(windows)]
fn adopt_service_identity(user_dir: &std::path::Path) {
    if !service::is_service_installed_and_running().0 {
        return;
    }
    let svc_file = default_data_dir(true).join("identity.json");
    let user_file = user_dir.join("identity.json");
    let Ok(svc_raw) = std::fs::read(&svc_file) else {
        tracing::warn!("service installed but {} is not readable", svc_file.display());
        return;
    };
    if std::fs::read(&user_file).ok().as_deref() == Some(svc_raw.as_slice()) {
        return;
    }
    let _ = std::fs::create_dir_all(user_dir);
    if user_file.exists() {
        let _ = std::fs::copy(&user_file, user_dir.join("identity.before-service.json"));
    }
    match std::fs::write(&user_file, &svc_raw) {
        Ok(()) => tracing::warn!("GUI identity differed from the service's; adopted the service identity"),
        Err(e) => tracing::warn!("could not adopt service identity: {e}"),
    }
}

fn main() -> Result<()> {
    let args = CliArgs::parse();
    init_logging(&args);

    if let Some(v) = args.set_autostart.as_deref() {
        let on = matches!(v, "on" | "1" | "true" | "yes");
        autostart::set_enabled(on)?;
        let data_dir = default_data_dir(false);
        let mut cfg = load_config(&data_dir);
        if !cfg.autostart_initialized {
            cfg.autostart_initialized = true;
            let _ = rdesk_core::config::save_config(&data_dir, &cfg);
        }
        return Ok(());
    }
    if args.install_service {
        let fallback_dir = default_data_dir(false);
        let sync_from = args.sync_dir.as_deref().or(Some(fallback_dir.as_path()));
        return service::install_windows_service(sync_from);
    }
    if args.uninstall_service {
        return service::uninstall_windows_service();
    }
    if args.service {
        return service::run_windows_service();
    }
    if args.host_agent {
        return service::run_headless_host_agent();
    }

    let Some(_single_instance) = tray::try_acquire_single_instance() else {
        tracing::info!("DeskControl GUI is already running; restored existing window.");
        return Ok(());
    };

    #[cfg(windows)]
    let service_running = service::is_service_installed_and_running().1;
    #[cfg(not(windows))]
    let service_running = false;

    let data_dir = default_data_dir(false);
    #[cfg(windows)]
    adopt_service_identity(&data_dir);
    let identity = load_or_create_identity(&data_dir)?;
    tracing::info!("local ID {} (service running: {service_running})", identity.peer_id);
    let mut config = load_config(&data_dir);
    if autostart::reconcile_on_startup(&mut config) {
        let _ = rdesk_core::config::save_config(&data_dir, &config);
    }
    if let Some(r) = args.relay {
        config.relay_url = r;
    }
    let otp = generate_otp();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (host_tx, mut net_host_rx) = mpsc::unbounded_channel::<HostEvent>();
    let (ui_host_tx, host_rx) = mpsc::unbounded_channel::<HostEvent>();
    // While hidden in the tray (autostart / close-to-tray) the UI loop may not
    // run, so pop the window from here: the Accept/Deny prompt and the active
    // session banner must always be visible on the host.
    rt.spawn(async move {
        while let Some(ev) = net_host_rx.recv().await {
            if matches!(ev, HostEvent::ConsentRequested(_) | HostEvent::SessionStarted(_)) {
                tray::restore_main_window();
            }
            if ui_host_tx.send(ev).is_err() {
                break;
            }
        }
    });
    let (viewer_tx, viewer_rx) = mpsc::unbounded_channel::<ViewerEvent>();

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([960.0, 660.0])
        .with_min_inner_size([780.0, 560.0])
        .with_title("DeskControl");
    #[cfg(target_os = "macos")]
    {
        // Unified, transparent title bar like modern Mac apps.
        viewport = viewport
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false);
    }
    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(Arc::new(icon));
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    let rt_handle = rt.handle().clone();
    let prefill_connect = args.connect;
    let start_hidden = args.background;
    eframe::run_native(
        "DeskControl",
        native_options,
        Box::new(move |cc| {
            ui::configure_fonts_and_theme(&cc.egui_ctx);
            let egui_ctx = cc.egui_ctx.clone();
            let repaint_cb = Arc::new(move || {
                egui_ctx.request_repaint();
            });
            let tray_wake_ctx = cc.egui_ctx.clone();
            let tray_rx = tray::spawn_tray(
                LOGO_PNG_BYTES,
                Arc::new(move || {
                    tray_wake_ctx.request_repaint();
                }),
            );
            let net = spawn_network_engine_with_mode(
                &rt_handle,
                identity.clone(),
                config.clone(),
                otp.clone(),
                host_tx,
                viewer_tx,
                repaint_cb,
                service_running,
            );
            let mut app = RdeskApp::new(
                rt_handle,
                data_dir,
                identity,
                config,
                otp,
                net,
                host_rx,
                viewer_rx,
                cc.egui_ctx.clone(),
            );
            app.set_tray_and_service(tray_rx, service_running);
            app.start_hidden = start_hidden;
            if let Some(cid) = prefill_connect {
                app.set_initial_remote_id(cid);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}
