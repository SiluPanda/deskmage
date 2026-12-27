//! Windows gives the first thread of a program 1 MB of stack, where macOS and
//! Linux give it 8. A debug build needs more than the one: ask for as much.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    let target = |what: &str| std::env::var(format!("CARGO_CFG_TARGET_{what}"));
    if target("OS").as_deref() == Ok("windows") {
        let flag = match target("ENV").as_deref() {
            Ok("msvc") => "/STACK:8388608",
            _ => "-Wl,--stack,8388608",
        };
        println!("cargo::rustc-link-arg-bins={flag}");
    }
}
