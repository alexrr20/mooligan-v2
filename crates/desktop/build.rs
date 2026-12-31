//! Embeds the app's icon on Windows.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = "../../packaging/windows";
    println!("cargo:rerun-if-changed={dir}/app.rc");
    println!("cargo:rerun-if-changed={dir}/icon.ico");
    embed_resource::compile(
        format!("{dir}/app.rc"),
        embed_resource::ParamsIncludeDirs([dir]),
    )
    .manifest_required()
    .expect("can't embed the icon");
}
