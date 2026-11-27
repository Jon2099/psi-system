fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut protoc = tonic_prost_build::Config::new();
    protoc.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    tonic_prost_build::configure()
        .extern_path(".trade_scan.v1", "::trade_scan")
        .type_attribute(".finance.v1.TradeReceiptLine", "#[derive(sqlx::FromRow)]")
        .compile_with_config(
            protoc,
            &[
                "proto/account.proto",
                "proto/finance.proto",
                "proto/integration.proto",
                "proto/psi.proto",
                "proto/directory.proto",
            ],
            &["proto"],
        )?;
    Ok(())
}
