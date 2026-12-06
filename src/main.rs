// SPDX-License-Identifier: GPL-3.0-only

fn main() -> cosmic::iced::Result {
    // Also bridges `log` records from dependencies, through the default `tracing-log` feature.
    tracing_subscriber::fmt::init();
    tracing::info!("starting volumes applet {}", env!("CARGO_PKG_VERSION"));
    cosmic_applet_volumes::run()
}
