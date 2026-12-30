/// Gives Afterimage.exe its icon, as number 1: the one its windows use.
fn main() {
    println!("cargo:rerun-if-changed=Assets/App.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        embed_resource::compile("Assets/App.rc", embed_resource::NONE).manifest_required().unwrap();
    }
}
