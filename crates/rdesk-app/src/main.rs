#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod audit;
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

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = CliArgs::parse();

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
    let identity = load_or_create_identity(&data_dir)?;
    let mut config = load_config(&data_dir);
    if let Some(r) = args.relay {
        config.relay_url = r;
    }
    let otp = generate_otp();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (host_tx, host_rx) = mpsc::unbounded_channel::<HostEvent>();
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
            if let Some(cid) = prefill_connect {
                app.set_initial_remote_id(cid);
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}
