fn main() {
    let attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "connect_gateway",
            "disconnect_gateway",
            "gateway_address",
            "gateway_proxies",
        ]));
    tauri_build::try_build(attributes).expect("failed to build the desktop application");
}
