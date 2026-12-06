use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::{fs, thread};

use anyhow::Result;
use formulaic::{find_digest, local_digest};
use sha2::{Digest, Sha256};
use tempfile::{TempDir, tempdir};

const ARCHIVE: &str = "demo-aarch64-apple-darwin.tar.gz";

fn project(extra: &str) -> Result<TempDir> {
    let dir = tempdir()?;
    fs::create_dir(dir.path().join("dist"))?;
    fs::write(dir.path().join("dist").join(ARCHIVE), b"demo archive")?;
    fs::write(
        dir.path().join("formulaic.toml"),
        format!("name='demo'\nversion='1.2.3'\nrepository='https://github.com/example/demo'\n{extra}"),
    )?;
    Ok(dir)
}

fn generate(root: &Path, args: &[&str]) -> Result<Output> {
    Ok(Command::new(env!("CARGO_BIN_EXE_formulaic"))
        .current_dir(root)
        .env_remove("GITHUB_TOKEN")
        .env_remove("GITHUB_ACCESS_TOKEN")
        .arg("--local")
        .args(args)
        .output()?)
}

#[test]
fn selects_manifest_tag_or_exact_custom_tag() -> Result<()> {
    let dir = project("")?;
    for (args, expected) in [(vec![], "v1.2.3"), (vec!["--tag", "cli/1.2.3+rc"], "cli%2F1.2.3%2Brc")] {
        let output = generate(dir.path(), &args)?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let formula = fs::read_to_string(dir.path().join("demo.rb"))?;
        assert!(formula.contains(&format!("/download/{expected}/{ARCHIVE}")));
        assert!(formula.contains("version \"1.2.3\""));
    }
    let mismatch = generate(dir.path(), &["--tag", "v2.0.0"])?;
    assert!(!mismatch.status.success());
    assert!(String::from_utf8(mismatch.stderr)?.contains("does not match manifest version"));
    Ok(())
}

#[test]
fn universal_installs_once_and_conflicting_archives_are_rejected() -> Result<()> {
    let dir = project("")?;
    let arch = dir.path().join("dist").join(ARCHIVE);
    let universal = arch.with_file_name("demo-universal-apple-darwin.tar.gz");
    fs::rename(&arch, &universal)?;
    let preview = generate(dir.path(), &["--dry-run"])?;
    assert!(preview.status.success());
    let formula = String::from_utf8(preview.stdout)?;
    assert_eq!(formula.matches("bin.install").count(), 1);
    assert_eq!(formula.matches("url    ").count(), 2);

    fs::write(arch, b"native archive")?;
    let output = generate(dir.path(), &[])?;
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr)?;
    assert!(error.contains("Ambiguous assets for mac/arm"));
    assert!(error.contains(ARCHIVE) && error.contains("demo-universal-apple-darwin.tar.gz"));
    assert!(!dir.path().join("demo.rb").exists());
    Ok(())
}

#[test]
fn ruby_treats_manifest_text_as_data() -> Result<()> {
    let dir = project(
        r#"description = 'Demo "quoted" #{1+1} \\ tool'
caveats = '''First line
EOS
#{2+2}'''
[bins]
'demo"cli' = 'bin/#{3+3}'
"#,
    )?;
    let output = generate(dir.path(), &[])?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let formula = fs::read_to_string(dir.path().join("demo.rb"))?;
    assert!(formula.contains(r#"bin.install "bin/\#{3+3}" => "demo\"cli""#));
    // Loading the generated file checks Ruby syntax as well as the actual
    // strings Homebrew receives (a syntax check alone misses interpolation).
    let ruby = Command::new(std::env::var_os("RUBY").unwrap_or_else(|| "ruby".into()))
        .current_dir(dir.path())
        .args([
            "-e",
            r#"
class Formula
  def self.desc(text); print text, "\n"; end
  def self.homepage(_); end
  def self.version(_); end
  def self.license(_); end
end
module OS
  def self.mac?; false; end
end
load File.expand_path('demo.rb')
print Demo.new.caveats
"#,
        ])
        .output()?;
    assert!(ruby.status.success(), "{}", String::from_utf8_lossy(&ruby.stderr));
    assert_eq!(
        String::from_utf8(ruby.stdout)?,
        "Demo \"quoted\" #{1+1} \\\\ tool\nFirst line\nEOS\n#{2+2}"
    );
    Ok(())
}

#[test]
fn local_digest_uses_sidecar_then_tarball_and_reports_missing_files() -> Result<()> {
    let dir = project("")?;
    let path = dir.path().join("dist").join(ARCHIVE);
    let sidecar = path.with_file_name(format!("{ARCHIVE}.sha256"));
    let digest = "a".repeat(64);
    fs::write(&sidecar, &digest)?;
    assert_eq!(local_digest(&path)?, digest);
    fs::write(sidecar, b"not a digest")?;
    assert_eq!(local_digest(&path)?, hex::encode(Sha256::digest(b"demo archive")));
    fs::remove_file(&path)?;
    assert_eq!(
        local_digest(&path).expect_err("local mode must not download").kind(),
        std::io::ErrorKind::NotFound
    );
    Ok(())
}

#[test]
fn download_fallback_hashes_assets_over_ten_mib() -> Result<()> {
    let dir = tempdir()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/archive", listener.local_addr()?);
    let block = [42u8; 16 * 1024];
    let blocks = 704; // 11 MiB
    let server = thread::spawn(move || -> std::io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        for line in BufReader::new(&stream).lines() {
            if line?.is_empty() {
                break;
            }
        }
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            blocks * block.len()
        )?;
        for _ in 0..blocks {
            stream.write_all(&block)?;
        }
        Ok(())
    });
    let digest = find_digest(dir.path().join("absent").to_str().expect("UTF-8 path"), &url)?;
    server.join().expect("server panicked")?;
    let mut expected = Sha256::new();
    for _ in 0..blocks {
        expected.update(block);
    }
    assert_eq!(digest, hex::encode(expected.finalize()));
    Ok(())
}
