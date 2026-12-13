fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/mark_feed.proto");
    tonic_build::compile_protos("proto/mark_feed.proto")?;
    Ok(())
}
