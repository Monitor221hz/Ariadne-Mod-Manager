#![cfg_attr(
    all(not(debug_assertions), target_os = "windows"),
    windows_subsystem = "windows"
)]

mod app;

use app::AriadneApp;
use ariadne_core::{Command, Driver};
use freya::prelude::*;

fn main() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let guard = rt.enter();

    let driver = Driver::spawn(rt.handle());

    launch(
        LaunchConfig::new().with_window(
            WindowConfig::new_app(AriadneApp::new(driver.conduit()))
                .with_title("Ariadne")
                .with_size(1280., 800.)
                .with_min_size(800., 600.),
        ),
    );

    drop(guard);
    rt.block_on(async {
        driver.execute(Command::Shutdown).await.ok();
        driver.join().await;
    });
}
