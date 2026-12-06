fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=migrations");
    let account_proto = "../account-server/proto";
    tonic_prost_build::configure()
        .generate_default_stubs(true)
        .compile_with_config(
            protoc()?,
            &["../account-server/proto/account.proto"],
            &[account_proto],
        )?;
    tonic_prost_build::configure()
        .extern_path(".trade_scan.v1", "::trade_scan")
        .type_attribute(".finance.v1.TradeReceiptLine", "#[derive(sqlx::FromRow)]")
        .compile_with_config(
            protoc()?,
            &[
                "proto/finance.proto",
                "proto/integration.proto",
                "proto/psi.proto",
                "../account-server/proto/directory.proto",
            ],
            &["proto", account_proto],
        )?;
    Ok(())
}

fn protoc() -> Result<tonic_prost_build::Config, Box<dyn std::error::Error>> {
    let mut config = tonic_prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    Ok(config)
}
