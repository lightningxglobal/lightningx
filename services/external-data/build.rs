fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/bbo.proto");
    tonic_build::configure()
        .enum_attribute(
            "externaldata.v1.InstrumentType",
            "#[derive(serde::Deserialize)] #[serde(rename_all = \"snake_case\")]",
        )
        .compile_protos(&["proto/bbo.proto"], &["proto"])?;
    Ok(())
}
