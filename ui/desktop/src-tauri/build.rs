fn main() {
    let attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "connect_gateway",
            "connect_management",
            "discover_gateway_servers",
            "disconnect_gateway",
            "gateway_selection",
            "gateway_control",
            "management_settings",
            "management_action",
        ]));
    tauri_build::try_build(attributes).expect("failed to build the desktop application");
}
