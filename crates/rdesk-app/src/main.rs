mod capture;
mod clipboard;
mod codec;
mod files;
mod host_session;
mod input;
mod net;
mod ui;

use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use rdesk_core::config::{default_data_dir, load_config, load_or_create_identity};
use rdesk_core::crypto::generate_otp;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

use crate::net::{spawn_network_engine, HostEvent, ViewerEvent};
use crate::ui::RdeskApp;

#[derive(Debug, Parser)]
#[command(name = "rdesk", about = "Encrypted remote desktop")]
struct CliArgs {
    #[arg(long)]
    relay: Option<String>,
    #[arg(long)]
    service: bool,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let args = CliArgs::parse();
    let data_dir = default_data_dir(args.service);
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

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([920.0, 620.0])
            .with_min_inner_size([640.0, 460.0])
            .with_title("rdesk"),
        ..Default::default()
    };

    let rt_handle = rt.handle().clone();
    eframe::run_native(
        "rdesk",
        native_options,
        Box::new(move |cc| {
            let egui_ctx = cc.egui_ctx.clone();
            let repaint_cb = Arc::new(move || {
                egui_ctx.request_repaint();
            });
            let net = spawn_network_engine(
                &rt_handle,
                identity.clone(),
                config.clone(),
                otp.clone(),
                host_tx,
                viewer_tx,
                repaint_cb,
            );
            Ok(Box::new(RdeskApp::new(
                data_dir,
                identity,
                config,
                otp,
                net,
                host_rx,
                viewer_rx,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"))?;

    Ok(())
}
