fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=../proto/trade_scan.proto");
    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path()?)
        .type_attribute(
            ".trade_scan.v1.Posting",
            "#[derive(serde::Serialize, serde::Deserialize)]",
        )
        .type_attribute(
            ".trade_scan.v1.PostingLine",
            "#[derive(serde::Serialize, serde::Deserialize)]",
        )
        .field_attribute(
            ".trade_scan.v1.PostingLine.amount_minor",
            "#[serde(with = \"minor_units\")]",
        )
        .field_attribute(
            ".trade_scan.v1.PostingLine.cost_minor",
            "#[serde(with = \"minor_units\")]",
        )
        .compile_protos(&["../proto/trade_scan.proto"], &["../proto"])?;
    Ok(())
}
