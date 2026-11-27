fn main() -> Result<(), Box<dyn std::error::Error>> {
    for (dir, file) in [
        ("../../proto", "ops.proto"),
        ("../../../account-server/proto", "account.proto"),
        ("../../../account-server/proto", "directory.proto"),
        ("../../../finance-server/proto", "integration.proto"),
        ("../../../finance-server/proto", "psi.proto"),
        ("../../../finance-server/proto", "finance.proto"),
    ] {
        let proto = format!("{dir}/{file}");
        println!("cargo:rerun-if-changed={proto}");
        let mut config = tonic_prost_build::Config::new();
        config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
        tonic_prost_build::configure()
            .type_attribute(".ops.v1", "#[derive(serde::Serialize, serde::Deserialize)]")
            .extern_path(".trade_scan.v1", "::trade_scan")
            .build_server(matches!(
                file,
                "integration.proto" | "psi.proto" | "directory.proto" | "ops.proto"
            ))
            .compile_with_config(config, &[proto.as_str()], &[dir])?;
    }
    Ok(())
}
