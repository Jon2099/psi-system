fn main() -> Result<(), Box<dyn std::error::Error>> {
    let proto = "../../account-server/proto/account.proto";
    println!("cargo:rerun-if-changed={proto}");
    println!("cargo:rerun-if-changed=migrations");
    println!("cargo:rerun-if-changed=vault");
    let mut prost = tonic_prost_build::Config::new();
    prost.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    tonic_prost_build::configure()
        .build_server(false)
        .compile_with_config(prost, &[proto], &["../../account-server/proto"])?;
    Ok(())
}
