//! Runs the Rust application directly on the machine's native backend.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
use nsh_platform_linux as platform;
#[cfg(target_os = "macos")]
use nsh_platform_macos as platform;
#[cfg(target_os = "windows")]
use nsh_platform_windows as platform;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn main() -> impl std::process::Termination {
    env_logger::init();
    platform::run_app(
        platform::AppSource::Rust(
            nsh_app_fluxmail::root()
                .app_id("com.example.fluxmail")
                .app_info_json(
                    r#"{"id":"com.example.fluxmail","name":"FluxMail","version":"1.0.0","build":1,"development":true}"#,
                )
                .capabilities_json(
                    r#"{"application":true,"clipboard":true,"picker":true,"openUrl":{"schemes":["https","http"]},"webview":{"hosts":[]},"windows":{"max":2}}"#,
                ),
        ),
        platform::AppOptions {
            title: "FluxMail".to_owned(),
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            app_id: "com.example.fluxmail".to_owned(),
            // `nsh run` and `nsh package` take the icon from nsh.json; `cargo run` names it here.
            #[cfg(target_os = "macos")]
            icon: Some(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/icon/macos.png").into()),
            #[cfg(target_os = "windows")]
            icon: Some(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/assets/icon/windows/FluxMail.ico"
                )
                .into(),
            ),
            size: (1200, 760),
            ..Default::default()
        },
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
compile_error!(
    "Run this binary on macOS, Windows or Linux; use the TSX entry with nsh run for iOS and Android."
);
