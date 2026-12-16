fn main() {
    println!("cargo:rerun-if-changed=limits.proto");
    tonic_build::compile_protos("limits.proto").unwrap();
}
