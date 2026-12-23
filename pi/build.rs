//! Compiles the two small C files and links the webcam and audio libraries.
use std::{env, fs, path::Path, process::Command};

fn run(cmd: &mut Command) {
    let ok = cmd.status().expect("could not start compiler").success();
    assert!(ok, "failed: {cmd:?}");
}

fn main() {
    let out = env::var("OUT_DIR").unwrap();
    let uvc = env::var("UVC_GADGET_SRC").unwrap_or("/opt/uvc-gadget".into());
    println!("cargo:rerun-if-env-changed=UVC_GADGET_SRC");
    println!("cargo:rerun-if-changed=c");
    let header = fs::read_to_string(format!("{uvc}/include/uvcgadget/video-source.h"))
        .expect("webcam library source not found; run install.sh first");
    let mut objs = Vec::new();
    for name in ["camera", "audio"] {
        let obj = format!("{out}/{name}.o");
        let mut c = Command::new("gcc");
        c.args(["-O2", "-Wall", "-Wextra", "-fPIC", "-c"])
            .arg(format!("c/{name}.c"))
            .args(["-o", &obj])
            .arg(format!("-I{uvc}/include/uvcgadget"))
            .arg(format!("-I{uvc}/lib"));
        // Newer library versions ask every source to say what type it is.
        if header.contains("VIDEO_SOURCE_STATIC") {
            c.arg("-DHAVE_SOURCE_TYPE");
        }
        run(&mut c);
        objs.push(obj);
    }
    let lib = format!("{out}/libnightwirec.a");
    let _ = fs::remove_file(&lib);
    run(Command::new("ar").arg("rcs").arg(&lib).args(&objs));
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static=nightwirec");
    let built = format!("{uvc}/build/lib");
    if Path::new(&built).exists() {
        println!("cargo:rustc-link-search=native={built}");
    }
    println!("cargo:rustc-link-lib=uvcgadget");
    println!("cargo:rustc-link-lib=asound");
}
