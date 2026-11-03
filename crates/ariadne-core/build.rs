use std::{env, fs, io, path::Path};

fn main() {
    let source = Path::new(&env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../supported");
    if !source.is_dir() {
        return;
    }

    let out_dir = env::var("OUT_DIR").unwrap();
    let profile = env::var("PROFILE").unwrap();
    let profile_dir = Path::new(&out_dir)
        .ancestors()
        .find(|p| p.file_name().is_some_and(|name| name == profile.as_str()))
        .expect("could not locate the cargo profile dir")
        .to_path_buf();
    let dest = profile_dir.join("supported");

    let mut files = 0;
    if let Err(err) = copy_dir(&source, &dest, &mut files) {
        println!("cargo:warning=could not copy supported game configs: {err}");
        return;
    }
    println!(
        "cargo:warning=copied {files} supported game config(s) to {}",
        dest.display()
    );

    for entry in fs::read_dir(&source).unwrap().flatten() {
        println!("cargo:rerun-if-changed={}", entry.path().display());
    }
}

fn copy_dir(source: &Path, dest: &Path, files: &mut usize) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let path = entry.path();
        let target = dest.join(entry.file_name());
        if path.is_dir() {
            copy_dir(&path, &target, files)?;
        } else {
            fs::copy(&path, &target)?;
            *files += 1;
        }
    }
    Ok(())
}
