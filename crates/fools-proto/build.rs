//! Compiles the vendored and own `.proto` files with protox, so no `protoc` is needed.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-changed=proto");
    let files = protox::compile(["virtax/init/guest.proto", "virtax/cluster/hosted.proto", "fools/guest.proto"], ["proto"])?;
    tonic_prost_build::configure().compile_fds(files)?;
    Ok(())
}
