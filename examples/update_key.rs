//! Create update signing keys, and sign or check update information.
//! `scripts/local.py sign-update` runs this; see docs/releasing.md.
use std::{error::Error, io::Write, path::Path};

#[path = "../src/update/manifest.rs"]
#[allow(dead_code)]
mod manifest;

const USAGE: &str = "Usage:
  update_key generate PRIVATE_KEY_FILE
  update_key sign PAYLOAD OUTPUT PUBLIC_KEYS PRIVATE_KEY_FILE...
  update_key verify FILE PUBLIC_KEYS";

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["generate", path] => generate(Path::new(path)),
        ["sign", payload, output, keys, private @ ..] if !private.is_empty() => {
            let private = private
                .iter()
                .map(std::fs::read)
                .collect::<Result<Vec<_>, _>>()?;
            let signed = manifest::sign(&std::fs::read(payload)?, &private)?;
            // Never publish something that released builds would reject.
            manifest::verify(&signed, &read_keys(keys)?).map_err(|error| {
                format!("{error}. Is this key's public half in {keys}, and is that released?")
            })?;
            std::fs::write(output, signed)?;
            Ok(())
        }
        ["verify", file, keys] => {
            let release = manifest::verify(&std::fs::read(file)?, &read_keys(keys)?)?;
            println!("{}", serde_json::to_string_pretty(&release)?);
            Ok(())
        }
        _ => Err(USAGE.into()),
    }
}

fn read_keys(path: &str) -> Result<Vec<Vec<u8>>, Box<dyn Error>> {
    Ok(manifest::parse_keys(&std::fs::read_to_string(path)?))
}

fn generate(path: &Path) -> Result<(), Box<dyn Error>> {
    let (private, public) = manifest::generate_key()?;
    let mut options = std::fs::OpenOptions::new();
    // Replacing a key by accident could end updates for every user.
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.write_all(&private)?;
    file.sync_all()?;
    println!("Private key: {}", path.display());
    println!("Keep it offline and never commit or upload it.");
    println!("Public key, for assets/update-keys.txt:\n{public}");
    Ok(())
}
