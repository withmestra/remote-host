// Generates the RustDesk message types from the .proto files the fork already carries (AGPL, taken as ours): the same files, the
// same pure-Rust generator, so the wire is the fork's own and nothing is copied that could drift.
fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let dir = format!("{out}/protos");
    std::fs::create_dir_all(&dir).unwrap();
    let rendezvous = "../rustdesk/libs/hbb_common/protos";
    let message = "../rustdesk/libs/base/protos";
    protobuf_codegen::Codegen::new()
        .pure()
        .out_dir(&dir)
        .inputs([format!("{rendezvous}/rendezvous.proto"), format!("{message}/message.proto")])
        .includes([rendezvous, message])
        .run()
        .expect("protobuf codegen failed");
    // Both files are `package hbb`, so each is a module of its own; the generated files carry inner attributes and must be file modules.
    let all = format!(
        "#[path = \"{dir}/rendezvous.rs\"]\npub mod rendezvous;\n#[path = \"{dir}/message.rs\"]\npub mod message;\n"
    );
    std::fs::write(format!("{out}/protos_all.rs"), all).unwrap();
    println!("cargo:rerun-if-changed={rendezvous}/rendezvous.proto");
    println!("cargo:rerun-if-changed={message}/message.proto");
    // The commit this was built from: Mestra builds from `git archive` of a tagged commit with one file added, `mestra-build-commit`
    // (40 hex digits). A build from a checkout says `uncommitted`.
    let commit = std::fs::read_to_string("mestra-build-commit").map(|s| s.trim().to_owned()).unwrap_or_default();
    let commit = if commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()) { commit } else { "uncommitted".to_owned() };
    println!("cargo:rustc-env=MESTRA_BUILD_COMMIT={commit}");
    println!("cargo:rerun-if-changed=mestra-build-commit");
    println!("cargo:rerun-if-changed=build.rs");
}
