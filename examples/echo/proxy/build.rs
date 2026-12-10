fn main() {
    // The proxy embeds this directory, including the generated WASM bundle.
    println!("cargo:rerun-if-changed=../www");
}
