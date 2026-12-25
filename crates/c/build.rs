use std::{env, path::PathBuf, process::Command};

fn main() {
    for path in ["schema.json", "schema.py", "dispatch.py"] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-env-changed=PYTHON");
    let python = env::var_os("PYTHON").unwrap_or_else(|| "python3".into());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let schema = out.join("schema.json");
    let status = Command::new(&python)
        .args(["-I", "schema.py", "build"])
        .arg(&schema)
        .status()
        .expect("Python 3 is required to generate the native contract");
    assert!(status.success(), "cannot select native SDK features");
    let status = Command::new(python)
        .args(["-I", "dispatch.py"])
        .arg(schema)
        .arg(out.join("dispatch.rs"))
        .status()
        .unwrap();
    assert!(status.success(), "cannot generate native SDK dispatch");
}
