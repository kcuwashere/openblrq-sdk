use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod api;

use clap::{Parser, Subcommand};
use ed25519_dalek::{Signer, SigningKey};
use openblrq_manifest::Manifest;
use openblrq_manifest::bundle::{self, MANIFEST_FILE, SERVER_FILE, SIGNATURE_FILE};

#[derive(Parser)]
#[command(
    name = "obq",
    version,
    about = "Build and publish OpenBLRQ experiences"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check openblrq.toml in the given directory.
    Check {
        #[arg(default_value = ".")]
        dir: PathBuf,
    },
    /// Print the BLAKE3 hash of a file, in the form the manifest uses.
    Hash { file: PathBuf },
    /// Put a bundle together: copy the components and assets into OUT and write the manifest
    /// with every file's hash and size.
    Build {
        /// The project directory with openblrq.toml.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// The server component.
        #[arg(long)]
        server: PathBuf,
        /// A client component, as NAME=PATH. It goes in client/NAME.wasm.
        #[arg(long = "client", value_name = "NAME=PATH")]
        clients: Vec<String>,
        /// A directory of assets, copied to assets/.
        #[arg(long)]
        assets: Option<PathBuf>,
        /// Where to write the bundle. Must not exist yet, or be empty.
        #[arg(long)]
        out: PathBuf,
    },
    /// Manage your creator key.
    Keys {
        #[command(subcommand)]
        command: KeysCommand,
    },
    /// Sign a built bundle with your creator key, and with --upload send it for review.
    Publish {
        #[arg(default_value = ".")]
        bundle: PathBuf,
        /// Your creator key. Defaults to the one `obq keys new` made.
        #[arg(long)]
        key: Option<PathBuf>,
        /// Upload the signed bundle and submit it for review. Needs `obq login` first. An
        /// interrupted upload continues where it stopped when you run this again.
        #[arg(long)]
        upload: bool,
    },
    /// Sign in to the platform by confirming a code in your browser.
    Login {
        /// The platform's address.
        #[arg(long, env = "OPENBLRQ_API")]
        api: Option<String>,
    },
    /// Sign out and forget the session on this computer.
    Logout,
}

#[derive(Subcommand)]
enum KeysCommand {
    /// Make a new creator key and print its public half, which you register with your account.
    New {
        /// Where to keep it. Defaults to ~/.config/openblrq/creator.key.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Print the public half of a creator key.
    Show {
        #[arg(long)]
        key: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Check { dir } => check(&dir),
        Command::Hash { file } => hash_file(&file).map(|(hash, _)| println!("{hash}")),
        Command::Build {
            dir,
            server,
            clients,
            assets,
            out,
        } => build(&dir, &server, &clients, assets.as_deref(), &out),
        Command::Keys {
            command: KeysCommand::New { out },
        } => keys_new(out),
        Command::Keys {
            command: KeysCommand::Show { key },
        } => load_key(key).map(|k| println!("{}", public_key(&k))),
        Command::Publish {
            bundle,
            key,
            upload,
        } => publish(&bundle, key, upload),
        Command::Login { api } => login(api),
        Command::Logout => logout(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

type Result<T> = std::result::Result<T, String>;

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| format!("can't read {}: {e}", path.display()))
}

fn check(dir: &Path) -> Result<()> {
    let path = dir.join(MANIFEST_FILE);
    let m = Manifest::parse(&read(&path)?).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{} {} looks fine", m.experience.id, m.experience.version);
    Ok(())
}

/// The manifest form of a file's hash, and its size. Reads in chunks, so large assets don't
/// have to fit in memory.
fn hash_file(path: &Path) -> Result<(String, u64)> {
    let mut file =
        fs::File::open(path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("can't read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((format!("blake3:{}", hasher.finalize().to_hex()), size))
}

fn copy_into(
    from: &Path,
    out: &Path,
    rel: &str,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    bundle::file_kind(rel).map_err(|e| e.to_string())?;
    let to = out.join(rel);
    if let Some(parent) = to.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    fs::copy(from, &to).map_err(|e| format!("can't copy {}: {e}", from.display()))?;
    files.insert(rel.to_owned(), to);
    Ok(())
}

fn copy_assets(
    root: &Path,
    dir: &Path,
    out: &Path,
    files: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .map_err(|e| format!("can't read {}: {e}", dir.display()))?
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| format!("can't read {}: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            copy_assets(root, &path, out, files)?;
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|_| format!("{} is outside the assets directory", path.display()))?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        copy_into(&path, out, &format!("assets/{rel}"), files)?;
    }
    Ok(())
}

fn build(
    dir: &Path,
    server: &Path,
    clients: &[String],
    assets: Option<&Path>,
    out: &Path,
) -> Result<()> {
    let source_path = dir.join(MANIFEST_FILE);
    let source = read(&source_path)?;
    let parsed = Manifest::parse(&source).map_err(|e| format!("{}: {e}", source_path.display()))?;
    if !parsed.files.is_empty() {
        return Err(format!(
            "{} already has a [files] table. Remove it; obq build writes it.",
            source_path.display()
        ));
    }
    if out.exists()
        && fs::read_dir(out)
            .map_err(|e| format!("{}: {e}", out.display()))?
            .next()
            .is_some()
    {
        return Err(format!("{} isn't empty", out.display()));
    }
    fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;

    let mut files = BTreeMap::new();
    copy_into(server, out, SERVER_FILE, &mut files)?;
    for c in clients {
        let (name, path) = c
            .split_once('=')
            .ok_or_else(|| format!("--client takes NAME=PATH, not {c}"))?;
        copy_into(
            Path::new(path),
            out,
            &format!("client/{name}.wasm"),
            &mut files,
        )?;
    }
    if let Some(assets) = assets {
        copy_assets(assets, assets, out, &mut files)?;
    }

    let mut manifest = source.trim_end().to_owned();
    manifest.push_str("\n\n# Written by obq build. Don't edit by hand.\n");
    for (rel, path) in &files {
        let (hash, size) = hash_file(path)?;
        manifest.push_str(&format!(
            "\n[files.\"{rel}\"]\nhash = \"{hash}\"\nsize = {size}\n"
        ));
    }
    let built = Manifest::parse(&manifest).map_err(|e| e.to_string())?;
    built.check_built().map_err(|e| e.to_string())?;
    fs::write(out.join(MANIFEST_FILE), &manifest).map_err(|e| format!("{}: {e}", out.display()))?;
    let digest = bundle::digest(&manifest).map_err(|e| e.to_string())?;
    println!(
        "Built {} {} in {} ({} {})\n{digest}",
        built.experience.id,
        built.experience.version,
        out.display(),
        files.len(),
        if files.len() == 1 { "file" } else { "files" }
    );
    Ok(())
}

/// `~/.config/openblrq`, where obq keeps your creator key and session.
fn config_dir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or("can't find your home directory; pass --out or --key")?;
    Ok(PathBuf::from(home).join(".config/openblrq"))
}

fn default_key_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("creator.key"))
}

fn public_key(key: &SigningKey) -> String {
    format!("ed25519:{}", hex(key.verifying_key().as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn keys_new(out: Option<PathBuf>) -> Result<()> {
    let path = match out {
        Some(p) => p,
        None => default_key_path()?,
    };
    if path.exists() {
        return Err(format!(
            "{} already exists. Keep using it, or move it away first.",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| format!("no randomness available: {e}"))?;
    let key = SigningKey::from_bytes(&seed);
    write_private(&path, &format!("{}\n", hex(&seed)))?;
    println!(
        "Your creator key is in {}. Keep it private and backed up.\nRegister this public key with your account:\n{}",
        path.display(),
        public_key(&key)
    );
    Ok(())
}

fn write_private(path: &Path, contents: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        file.write_all(contents.as_bytes())
            .map_err(|e| format!("{}: {e}", path.display()))
    }
    #[cfg(not(unix))]
    fs::write(path, contents).map_err(|e| format!("{}: {e}", path.display()))
}

fn load_key(path: Option<PathBuf>) -> Result<SigningKey> {
    let path = match path {
        Some(p) => p,
        None => default_key_path()?,
    };
    let text = read(&path)?;
    let text = text.trim();
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{} isn't a creator key", path.display()));
    }
    let mut seed = [0u8; 32];
    for (i, byte) in seed.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("{} isn't a creator key", path.display()))?;
    }
    Ok(SigningKey::from_bytes(&seed))
}

fn publish(dir: &Path, key: Option<PathBuf>, upload: bool) -> Result<()> {
    let text = read(&dir.join(MANIFEST_FILE))?;
    let manifest = Manifest::parse(&text).map_err(|e| e.to_string())?;
    manifest.check_built().map_err(|e| e.to_string())?;
    for (rel, entry) in &manifest.files {
        let (hash, size) = hash_file(&dir.join(rel))?;
        if hash != entry.hash || size != entry.size {
            return Err(format!(
                "{rel} changed since obq build. Build the bundle again."
            ));
        }
    }
    // Check the session before signing, so a failed upload doesn't leave you guessing.
    let credentials = if upload {
        Some(api::Credentials::load()?)
    } else {
        None
    };
    let key = load_key(key)?;
    let digest = bundle::digest(&text).map_err(|e| e.to_string())?;
    let signature = key.sign(&bundle::signing_message(&digest));
    let sig = serde_json::json!({
        "format": 1,
        "digest": digest,
        "key": public_key(&key),
        "signature": hex(&signature.to_bytes()),
    });
    fs::write(
        dir.join(SIGNATURE_FILE),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&sig).map_err(|e| e.to_string())?
        ),
    )
    .map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = format!("{} {}", manifest.experience.id, manifest.experience.version);
    let Some(credentials) = credentials else {
        println!("Signed {name} ({digest}).\nTo send it for review, run obq publish --upload.");
        return Ok(());
    };
    let client = api::Client::new(api::base(&credentials.api)?, Some(credentials.token));
    let started: api::Upload = client
        .json(
            "POST",
            "/bundles",
            Some(&serde_json::json!({"manifest": text, "signature": sig})),
            false,
        )
        .map_err(|e| upload_error(e, &sig))?;
    if started.status != "uploading" {
        println!(
            "{name} was already uploaded ({}).",
            status_text(&started.status)
        );
        return Ok(());
    }
    let total: u64 = started.missing.iter().map(|m| m.size).sum();
    let count = manifest.files.len();
    println!(
        "Uploading {name}: {} of {count} {} to send ({}).",
        started.missing.len(),
        if count == 1 { "file" } else { "files" },
        human_size(total)
    );
    for blob in &started.missing {
        let path = dir.join(&blob.path);
        let bytes = fs::read(&path).map_err(|e| format!("can't read {}: {e}", path.display()))?;
        if bytes.len() as u64 != blob.size
            || format!("blake3:{}", blake3::hash(&bytes).to_hex()) != blob.hash
        {
            return Err(format!(
                "{} changed since obq build. Build the bundle again.",
                blob.path
            ));
        }
        println!("  {} ({})", blob.path, human_size(blob.size));
        put_with_retries(&client, &started.bundle_id, &blob.hash, bytes)?;
    }
    let submitted: api::Upload = client.json(
        "POST",
        &format!("/bundles/{}/submit", started.bundle_id),
        None,
        false,
    )?;
    println!(
        "{name} is {}. Its status is in your creator dashboard.",
        status_text(&submitted.status)
    );
    Ok(())
}

/// A file upload, tried again after a dropped connection. API refusals aren't retried.
fn put_with_retries(client: &api::Client, bundle: &str, hash: &str, bytes: Vec<u8>) -> Result<()> {
    let mut wait = std::time::Duration::from_secs(2);
    for attempt in 1..=4 {
        match client.put_blob(bundle, hash, bytes.clone()) {
            Ok(()) => return Ok(()),
            Err(api::ApiErrorOr::Other(e)) if attempt < 4 => {
                eprintln!("  {e}; trying again in {}s", wait.as_secs());
                std::thread::sleep(wait);
                wait *= 2;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    unreachable!()
}

/// What to do about an upload the API refused at the start.
fn upload_error(e: api::ApiErrorOr, sig: &serde_json::Value) -> String {
    let hint = match e.code() {
        Some("unknown_creator_key") => format!(
            "\nRegister this key in your creator dashboard, or sign with one you registered:\n{}",
            sig["key"].as_str().unwrap_or_default()
        ),
        Some("version_not_higher") => {
            "\nRaise experience.version in openblrq.toml, then run obq build again.".to_owned()
        }
        _ => String::new(),
    };
    format!("{e}{hint}")
}

fn status_text(status: &str) -> &str {
    match status {
        "uploading" => "still uploading",
        "queued" => "waiting for review",
        "in_review" => "in review",
        "blocked" => "stopped by automated checks",
        "approved" => "approved",
        "rejected" => "rejected",
        "released" => "released",
        other => other,
    }
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b >= 1024 * 1024 => format!("{:.1} MiB", b as f64 / (1024.0 * 1024.0)),
        b if b >= 1024 => format!("{:.0} KiB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}

fn login(api: Option<String>) -> Result<()> {
    let api = api.ok_or("Give the platform's address with --api, or set OPENBLRQ_API.")?;
    let base = api::base(&api)?;
    let client = api::Client::new(base.clone(), None);
    let codes: api::Codes = client.json(
        "POST",
        "/device-codes",
        Some(&serde_json::json!({"client_kind": "cli"})),
        true,
    )?;
    let link = format!("{}?code={}", codes.verification_url, codes.user_code);
    println!(
        "To sign in, open this page and confirm the code {}:\n\n  {link}\n",
        codes.user_code
    );
    open_browser(&link);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(codes.expires_in);
    let interval = std::time::Duration::from_secs(codes.interval.max(1));
    let token = loop {
        if std::time::Instant::now() > deadline {
            return Err("The code expired. Run obq login again.".into());
        }
        std::thread::sleep(interval);
        match client.json::<api::SignedIn>(
            "POST",
            "/device-codes/token",
            Some(&serde_json::json!({"device_code": codes.device_code})),
            true,
        ) {
            Ok(s) => break s.token,
            Err(e) if e.code() == Some("authorization_pending") => continue,
            Err(e) if e.code() == Some("rate_limited") => {
                std::thread::sleep(interval);
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    };
    let me: api::Me =
        api::Client::new(base.clone(), Some(token.clone())).json("GET", "/account", None, false)?;
    api::Credentials { api: base, token }.save()?;
    println!(
        "Signed in as {}. The session is kept in {}.",
        me.display_name,
        api::credentials_path()?.display()
    );
    Ok(())
}

/// Opens `url` in the default browser, if there is one. The link is printed either way.
fn open_browser(url: &str) {
    let opener: &[&str] = if cfg!(target_os = "macos") {
        &["open"]
    } else if cfg!(windows) {
        &["cmd", "/C", "start", ""]
    } else {
        &["xdg-open"]
    };
    let _ = std::process::Command::new(opener[0])
        .args(&opener[1..])
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

fn logout() -> Result<()> {
    let Ok(credentials) = api::Credentials::load() else {
        println!("You weren't signed in.");
        return Ok(());
    };
    let client = api::Client::new(api::base(&credentials.api)?, Some(credentials.token));
    let ended = client.json::<serde_json::Value>("DELETE", "/session", None, true);
    fs::remove_file(api::credentials_path()?).map_err(|e| e.to_string())?;
    match ended {
        Ok(_) => println!("Signed out."),
        Err(e) if e.code() == Some("unauthenticated") => println!("Signed out."),
        Err(e) => println!(
            "Removed the session from this computer, but couldn't end it on the platform ({e}). \
             You can end it from your account."
        ),
    }
    Ok(())
}
