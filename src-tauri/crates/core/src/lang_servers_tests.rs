use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use axum::{body::Body, extract::State, http::StatusCode, routing::get, Router};
use serde_json::{json, Value};

use super::*;
use crate::{
    context::{tests::Recorder, Dirs, Options},
    extensions::{ext_uninstall, sha256_hex},
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("baton-ls-{name}-{}-{}", std::process::id(), random_hex()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_ext_manifest(data_dir: &Path, ext_id: &str, enabled: bool, servers: Value) {
    let ext_root = data_dir.join("extensions");
    let ext_dir = ext_root.join(ext_id);
    std::fs::create_dir_all(&ext_dir).unwrap();
    let manifest = json!({
        "id": ext_id,
        "name": ext_id,
        "version": "1.0.0",
        "contributes": {
            "languageServers": servers
        }
    });
    std::fs::write(ext_dir.join("extension.json"), manifest.to_string()).unwrap();

    let state_path = ext_root.join("state.json");
    let mut state: BTreeMap<String, Value> = std::fs::read(&state_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    state.insert(
        ext_id.to_string(),
        json!({ "enabled": enabled, "installedAt": 1, "source": "test" }),
    );
    std::fs::write(state_path, serde_json::to_vec_pretty(&state).unwrap()).unwrap();
}

#[cfg(unix)]
fn write_executable(dir: &Path, name: &str, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    std::fs::write(&p, script).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

async fn serve_bytes(routes: Vec<(String, Vec<u8>)>) -> (String, tokio::task::JoinHandle<()>) {
    let map: Arc<BTreeMap<String, Vec<u8>>> = Arc::new(routes.into_iter().collect());
    let app = Router::new()
        .route(
            "/{*path}",
            get(
                |State(map): State<Arc<BTreeMap<String, Vec<u8>>>>,
                 axum::extract::Path(path): axum::extract::Path<String>| async move {
                    match map.get(&path) {
                        Some(bytes) => (StatusCode::OK, Body::from(bytes.clone())),
                        None => (StatusCode::NOT_FOUND, Body::from("not found")),
                    }
                },
            ),
        )
        .with_state(map);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{}", addr.port()), handle)
}

fn make_gz(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

fn make_tar_gz(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(enc);
    for (name, data, mode) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(*mode);
        header.set_cksum();
        tar.append_data(&mut header, name, *data).unwrap();
    }
    let enc = tar.into_inner().unwrap();
    enc.finish().unwrap()
}

fn make_zip(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(cursor);
    for (name, data, mode) in entries {
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(*mode);
        zip.start_file(*name, opts).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn validates_specs_and_skips_invalid_entries() {
    let good_hash = sha256_hex(b"hello");
    let raw = json!([
        // 0: valid download
        {
            "id": "rust-analyzer",
            "name": "rust-analyzer",
            "languages": [{"id": "rust", "extensions": [".rs"]}],
            "rootMarkers": ["Cargo.toml"],
            "command": {"program": "rust-analyzer", "args": []},
            "install": {
                "download": {
                    "version": "2026-04-06",
                    "targets": {
                        "macos-aarch64": {
                            "url": "https://example.com/ra.gz",
                            "sha256": good_hash,
                            "size": 5,
                            "archive": "gz",
                            "bin": "rust-analyzer"
                        }
                    }
                }
            }
        },
        // 1: duplicate id -> skipped
        {
            "id": "rust-analyzer",
            "name": "dup",
            "languages": [{"id": "rust", "extensions": [".rs"]}],
            "command": {"program": "rust-analyzer"}
        },
        // 2: valid npm with prerelease & scoped pkg
        {
            "id": "ts-ls",
            "name": "TypeScript",
            "languages": [{"id": "typescriptreact", "extensions": [".tsx"], "filenames": ["tsconfig.json"]}],
            "command": {"program": "typescript-language-server", "args": ["--stdio"]},
            "install": {
                "npm": {
                    "packages": {
                        "@scope/my-pkg": "1.2.3-beta.1",
                        "typescript": "5.8.3"
                    },
                    "bin": "typescript-language-server"
                }
            }
        },
        // 3: valid go with +incompatible
        {
            "id": "gopls",
            "name": "gopls",
            "languages": [{"id": "go", "extensions": [".go"]}, {"id": "go.mod", "filenames": ["go.mod"]}],
            "command": {"program": "gopls"},
            "install": {
                "go": {
                    "module": "golang.org/x/tools/gopls",
                    "version": "v0.18.1-rc.1",
                    "bin": "gopls"
                }
            }
        },
        // 4: invalid id uppercase
        {
            "id": "BadId",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"}
        },
        // 5: command.program with slash
        {
            "id": "bad-prog-slash",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "/usr/bin/gopls"}
        },
        // 6: command.program leading dash
        {
            "id": "bad-prog-dash",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "--evil"}
        },
        // 7: extension missing leading dot
        {
            "id": "bad-ext",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": ["go"]}],
            "command": {"program": "gopls"}
        },
        // 8: http non-localhost download
        {
            "id": "bad-http",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": {
                        "macos-aarch64": {
                            "url": "http://example.com/a",
                            "sha256": good_hash,
                            "size": 5,
                            "archive": "none",
                            "bin": "a"
                        }
                    }
                }
            }
        },
        // 9: size > 500MB
        {
            "id": "too-big",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": {
                        "macos-aarch64": {
                            "url": "https://example.com/a",
                            "sha256": good_hash,
                            "size": 500 * 1024 * 1024 + 1,
                            "archive": "none",
                            "bin": "a"
                        }
                    }
                }
            }
        },
        // 10: bad sha256
        {
            "id": "bad-hash",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": {
                        "macos-aarch64": {
                            "url": "https://example.com/a",
                            "sha256": "deadbeef",
                            "size": 5,
                            "archive": "none",
                            "bin": "a"
                        }
                    }
                }
            }
        },
        // 11: bad bin rel path
        {
            "id": "bad-bin",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": {
                        "macos-aarch64": {
                            "url": "https://example.com/a",
                            "sha256": good_hash,
                            "size": 5,
                            "archive": "none",
                            "bin": "../escape"
                        }
                    }
                }
            }
        },
        // 12: npm range version rejected
        {
            "id": "bad-npm-range",
            "name": "Bad",
            "languages": [{"id": "ts", "extensions": [".ts"]}],
            "command": {"program": "ts"},
            "install": {
                "npm": { "packages": { "typescript": "^5.8.3" }, "bin": "ts" }
            }
        },
        // 13: npm tag rejected
        {
            "id": "bad-npm-tag",
            "name": "Bad",
            "languages": [{"id": "ts", "extensions": [".ts"]}],
            "command": {"program": "ts"},
            "install": {
                "npm": { "packages": { "typescript": "latest" }, "bin": "ts" }
            }
        },
        // 14: bad npm package name
        {
            "id": "bad-npm-pkg",
            "name": "Bad",
            "languages": [{"id": "ts", "extensions": [".ts"]}],
            "command": {"program": "ts"},
            "install": {
                "npm": { "packages": { "BadUpper": "1.0.0" }, "bin": "ts" }
            }
        },
        // 15: bad go version (missing v)
        {
            "id": "bad-go-ver",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"},
            "install": {
                "go": { "module": "golang.org/x/tools/gopls", "version": "0.18.1", "bin": "gopls" }
            }
        },
        // 16: bad go module (leading dash)
        {
            "id": "bad-go-mod",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"},
            "install": {
                "go": { "module": "-evil.com/x", "version": "v1.0.0", "bin": "gopls" }
            }
        },
        // 17: unknown platform key
        {
            "id": "bad-plat",
            "name": "Bad",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls"},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": {
                        "freebsd-x86_64": {
                            "url": "https://example.com/a",
                            "sha256": good_hash,
                            "size": 5,
                            "archive": "none",
                            "bin": "a"
                        }
                    }
                }
            }
        },
        // 18: broken JSON shape
        "not-an-object"
    ]);
    let mut contributes = Map::new();
    contributes.insert(KIND.into(), raw);
    let specs = parse_specs("test-ext", &contributes);
    let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["rust-analyzer", "ts-ls", "gopls"]);
}

#[cfg(unix)]
#[tokio::test]
async fn path_vs_own_copy_precedence_and_blocked_status() {
    let base = temp_dir("precedence");
    let data = base.join("data");
    let bin_dir = base.join("bin");
    let path_bin = write_executable(&bin_dir, "my-lsp", "#!/bin/sh\necho path\n");
    let empty_bin = base.join("empty-bin");
    std::fs::create_dir_all(&empty_bin).unwrap();

    write_ext_manifest(
        &data,
        "lang-demo",
        false,
        json!([
            {
                "id": "my-lsp",
                "name": "My LSP",
                "languages": [{"id": "demo", "extensions": [".dm"]}],
                "command": {"program": "my-lsp", "args": ["--stdio"]},
                "install": {
                    "npm": { "packages": { "my-lsp": "1.0.0" }, "bin": "my-lsp" }
                }
            },
            {
                "id": "go-lsp",
                "name": "Go LSP",
                "languages": [{"id": "go", "extensions": [".go"]}],
                "command": {"program": "gopls"},
                "install": {
                    "go": { "module": "golang.org/x/tools/gopls", "version": "v0.18.0", "bin": "gopls" }
                }
            },
            {
                "id": "dl-only-win",
                "name": "Win Only",
                "languages": [{"id": "win", "extensions": [".win"]}],
                "command": {"program": "win-lsp"},
                "install": {
                    "download": {
                        "version": "1.0.0",
                        "targets": {
                            "windows-x86_64": {
                                "url": "https://example.com/win.zip",
                                "sha256": sha256_hex(b"x"),
                                "size": 1234,
                                "archive": "zip",
                                "bin": "win.exe"
                            }
                        }
                    }
                }
            }
        ]),
    );

    // 1. On PATH (no node/npm/go)
    let list = list_servers_inner(&data, Some(bin_dir.as_os_str()), Some("macos-aarch64")).await.unwrap();
    assert_eq!(list.len(), 3);
    assert!(!list[0].enabled);
    assert_eq!(list[0].source, ServerSource::System { path: path_bin.clone() });
    assert!(list[0].can_install);
    assert!(list[0].blocked.as_deref().unwrap().contains("Node.js"));
    assert_eq!(list[1].source, ServerSource::Missing);
    assert!(list[1].blocked.as_deref().unwrap().contains("Go"));
    assert!(!list[2].can_install);
    assert_eq!(list[2].size, None);

    // Check size & can_install on matching platform
    let win_list = list_servers_inner(&data, Some(empty_bin.as_os_str()), Some("windows-x86_64")).await.unwrap();
    assert!(win_list[2].can_install);
    assert_eq!(win_list[2].size, Some(1234));

    // Launch resolves to PATH copy with args and PATH env
    let root = base.join("project");
    let launched = launch_inner(&data, "lang-demo", "my-lsp", &root, Some(bin_dir.as_os_str())).await.unwrap();
    assert_eq!(launched.program, path_bin);
    assert_eq!(launched.args, vec![OsString::from("--stdio")]);
    assert_eq!(launched.env, vec![(OsString::from("PATH"), bin_dir.as_os_str().to_os_string())]);

    // 2. Baton's own copy overrides PATH
    let own_dir = server_dir(&data, "lang-demo", "my-lsp");
    write_executable(&own_dir, "my-lsp-own", "#!/bin/sh\necho own\n");
    let meta = InstalledMeta {
        version: "my-lsp@0.9.0".into(),
        kind: InstalledKind::Bin { path: "my-lsp-own".into(), args: Vec::new() },
    };
    std::fs::write(own_dir.join(INSTALLED_FILE), serde_json::to_vec(&meta).unwrap()).unwrap();

    let list = list_servers_inner(&data, Some(bin_dir.as_os_str()), Some("macos-aarch64")).await.unwrap();
    assert_eq!(
        list[0].source,
        ServerSource::Installed { version: "my-lsp@0.9.0".into(), outdated: true }
    );
    let launched = launch_inner(&data, "lang-demo", "my-lsp", &root, Some(bin_dir.as_os_str())).await.unwrap();
    assert_eq!(launched.program, own_dir.join("my-lsp-own"));

    // 3. Uninstall removes own copy only; PATH copy remains
    uninstall_server_inner(&data, "lang-demo", "my-lsp").unwrap();
    assert!(path_bin.is_file());
    let list = list_servers_inner(&data, Some(bin_dir.as_os_str()), Some("macos-aarch64")).await.unwrap();
    assert_eq!(list[0].source, ServerSource::System { path: path_bin });

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[tokio::test]
async fn rustup_proxy_checked_via_rustup_which() {
    let base = temp_dir("rustup-proxy");
    let data = base.join("data");
    let cargo_bin = base.join("cargo-bin");
    std::fs::create_dir_all(&cargo_bin).unwrap();

    // Fake rustup that fails `which rust-analyzer`
    let rustup = write_executable(&cargo_bin, "rustup", "#!/bin/sh\nexit 1\n");
    std::os::unix::fs::symlink(&rustup, cargo_bin.join("rust-analyzer")).unwrap();

    write_ext_manifest(
        &data,
        "lang-rust",
        true,
        json!([{
            "id": "rust-analyzer",
            "name": "rust-analyzer",
            "languages": [{"id": "rust", "extensions": [".rs"]}],
            "command": {"program": "rust-analyzer"}
        }]),
    );

    let list = list_servers_inner(&data, Some(cargo_bin.as_os_str()), Some("macos-aarch64")).await.unwrap();
    assert_eq!(list[0].source, ServerSource::Missing);
    assert!(launch_inner(&data, "lang-rust", "rust-analyzer", &base, Some(cargo_bin.as_os_str())).await.is_err());

    // Now fake rustup succeeds `which rust-analyzer`
    write_executable(&cargo_bin, "rustup", "#!/bin/sh\n[ \"$1\" = \"which\" ] && [ \"$2\" = \"rust-analyzer\" ]\n");
    let list = list_servers_inner(&data, Some(cargo_bin.as_os_str()), Some("macos-aarch64")).await.unwrap();
    assert_eq!(list[0].source, ServerSource::System { path: cargo_bin.join("rust-analyzer") });

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn downloads_all_archive_kinds_from_local_http_server() {
    let base = temp_dir("downloads");
    let data = base.join("data");
    let payload = b"#!/bin/sh\necho server-ok\n";

    let raw_bytes = payload.to_vec();
    let gz_bytes = make_gz(payload);
    let targz_bytes = make_tar_gz(&[("nested/bin/srv-tar", payload, 0o644)]);
    let zip_bytes = make_zip(&[("nested/srv-zip", payload, 0o644)]);

    let (url_base, server_task) = serve_bytes(vec![
        ("raw".into(), raw_bytes.clone()),
        ("gz".into(), gz_bytes.clone()),
        ("tar.gz".into(), targz_bytes.clone()),
        ("zip".into(), zip_bytes.clone()),
    ])
    .await;

    let plat = "macos-aarch64";
    write_ext_manifest(
        &data,
        "lang-dl",
        true,
        json!([
            {
                "id": "srv-none",
                "name": "None",
                "languages": [{"id": "a", "extensions": [".a"]}],
                "command": {"program": "srv-none", "args": ["--raw"]},
                "install": {
                    "download": {
                        "version": "1.0.0",
                        "targets": { plat: { "url": format!("{url_base}/raw"), "sha256": sha256_hex(&raw_bytes), "size": raw_bytes.len(), "archive": "none", "bin": "srv-none" } }
                    }
                }
            },
            {
                "id": "srv-gz",
                "name": "Gz",
                "languages": [{"id": "b", "extensions": [".b"]}],
                "command": {"program": "srv-gz"},
                "install": {
                    "download": {
                        "version": "1.0.0",
                        "targets": { plat: { "url": format!("{url_base}/gz"), "sha256": sha256_hex(&gz_bytes), "size": gz_bytes.len(), "archive": "gz", "bin": "bin/srv-gz" } }
                    }
                }
            },
            {
                "id": "srv-tar",
                "name": "TarGz",
                "languages": [{"id": "c", "extensions": [".c"]}],
                "command": {"program": "srv-tar"},
                "install": {
                    "download": {
                        "version": "1.0.0",
                        "targets": { plat: { "url": format!("{url_base}/tar.gz"), "sha256": sha256_hex(&targz_bytes), "size": targz_bytes.len(), "archive": "tarGz", "bin": "nested/bin/srv-tar" } }
                    }
                }
            },
            {
                "id": "srv-zip",
                "name": "Zip",
                "languages": [{"id": "d", "extensions": [".d"]}],
                "command": {"program": "srv-zip"},
                "install": {
                    "download": {
                        "version": "1.0.0",
                        "targets": { plat: { "url": format!("{url_base}/zip"), "sha256": sha256_hex(&zip_bytes), "size": zip_bytes.len(), "archive": "zip", "bin": "nested/srv-zip" } }
                    }
                }
            }
        ]),
    );

    // Pre-create a stale temp dir for srv-none AND an active temp dir for a sibling server.
    let ext_ls_dir = servers_root(&data).join("lang-dl");
    let stale_tmp = ext_ls_dir.join(".tmp-srv-none-stale");
    let sibling_tmp = ext_ls_dir.join(".tmp-other-active");
    std::fs::create_dir_all(&stale_tmp).unwrap();
    std::fs::create_dir_all(&sibling_tmp).unwrap();

    for (id, rel) in [
        ("srv-none", "srv-none"),
        ("srv-gz", "bin/srv-gz"),
        ("srv-tar", "nested/bin/srv-tar"),
        ("srv-zip", "nested/srv-zip"),
    ] {
        install_server_inner(&data, "lang-dl", id, None, Some(plat)).await.unwrap();
        let launch = launch_inner(&data, "lang-dl", id, &base, None).await.unwrap();
        let expected = server_dir(&data, "lang-dl", id).join(rel);
        assert_eq!(launch.program, expected);
        assert_eq!(std::fs::read(&expected).unwrap(), payload);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&expected).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0, "{id} should be executable");
        }
    }

    assert!(!stale_tmp.exists(), "stale temp dir for the same server should be cleaned");
    assert!(sibling_tmp.exists(), "temp dir of a different sibling server must be left alone");

    server_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn wrong_checksum_or_size_keeps_old_version() {
    let base = temp_dir("checksum-keeps-old");
    let data = base.join("data");
    let v1 = b"v1-binary-data".to_vec();
    let v2_tampered = b"v2-tampered-xx".to_vec();
    let v2_oversized = vec![b'a'; 64];

    let (url_base, server_task) = serve_bytes(vec![
        ("v1".into(), v1.clone()),
        ("v2-bad".into(), v2_tampered.clone()),
        ("v2-big".into(), v2_oversized.clone()),
    ])
    .await;

    let plat = "macos-aarch64";
    write_ext_manifest(
        &data,
        "lang-dl",
        true,
        json!([{
            "id": "srv",
            "name": "Srv",
            "languages": [{"id": "a", "extensions": [".a"]}],
            "command": {"program": "srv"},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": { plat: { "url": format!("{url_base}/v1"), "sha256": sha256_hex(&v1), "size": v1.len(), "archive": "none", "bin": "srv" } }
                }
            }
        }]),
    );
    install_server_inner(&data, "lang-dl", "srv", None, Some(plat)).await.unwrap();

    // Update manifest with wrong checksum
    write_ext_manifest(
        &data,
        "lang-dl",
        true,
        json!([{
            "id": "srv",
            "name": "Srv",
            "languages": [{"id": "a", "extensions": [".a"]}],
            "command": {"program": "srv"},
            "install": {
                "download": {
                    "version": "2.0.0",
                    "targets": { plat: { "url": format!("{url_base}/v2-bad"), "sha256": sha256_hex(&v1), "size": v2_tampered.len(), "archive": "none", "bin": "srv" } }
                }
            }
        }]),
    );
    let err = install_server_inner(&data, "lang-dl", "srv", None, Some(plat)).await.unwrap_err();
    assert!(err.message.contains("변조"));

    // v1 is untouched
    let dir = server_dir(&data, "lang-dl", "srv");
    assert_eq!(std::fs::read(dir.join("srv")).unwrap(), v1);
    assert_eq!(read_installed(&dir).unwrap().version, "1.0.0");

    // Update manifest where server sends more bytes than declared size
    write_ext_manifest(
        &data,
        "lang-dl",
        true,
        json!([{
            "id": "srv",
            "name": "Srv",
            "languages": [{"id": "a", "extensions": [".a"]}],
            "command": {"program": "srv"},
            "install": {
                "download": {
                    "version": "2.0.0",
                    "targets": { plat: { "url": format!("{url_base}/v2-big"), "sha256": sha256_hex(&v2_oversized), "size": 10, "archive": "none", "bin": "srv" } }
                }
            }
        }]),
    );
    let err = install_server_inner(&data, "lang-dl", "srv", None, Some(plat)).await.unwrap_err();
    assert!(err.message.contains("예상보다 커요"));
    assert_eq!(std::fs::read(dir.join("srv")).unwrap(), v1);

    // No temp dir leftovers
    let leftovers: Vec<_> = std::fs::read_dir(servers_root(&data).join("lang-dl"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
        .collect();
    assert!(leftovers.is_empty());

    server_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn refuses_evil_tar_and_zip_entries() {
    let base = temp_dir("evil-archives");

    // Helper: write tar with raw header bytes (bypassing tar::Builder's path check)
    let build_raw_tar_gz = |path_bytes: &[u8], entry_type: tar::EntryType, link_bytes: Option<&[u8]>, body: &[u8]| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(entry_type);
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        let raw = header.as_mut_bytes();
        raw[..path_bytes.len()].copy_from_slice(path_bytes);
        if let Some(link) = link_bytes {
            raw[157..157 + link.len()].copy_from_slice(link);
        }
        header.set_cksum();

        let mut tar_bytes = Vec::new();
        tar_bytes.extend_from_slice(header.as_bytes());
        tar_bytes.extend_from_slice(body);
        let pad = (512 - (body.len() % 512)) % 512;
        tar_bytes.extend(std::iter::repeat_n(0u8, pad));
        tar_bytes.extend(std::iter::repeat_n(0u8, 1024));
        make_gz(&tar_bytes)
    };

    // 1. Tar with `../escape`
    let f = base.join("dotdot.tar.gz");
    std::fs::write(&f, build_raw_tar_gz(b"../escape", tar::EntryType::Regular, None, b"x")).unwrap();
    let d = base.join("out1");
    std::fs::create_dir_all(&d).unwrap();
    assert!(extract_archive(&f, &d, Archive::TarGz, "bin", MAX_UNPACKED_BYTES).is_err());

    // 2. Tar with `/etc/evil`
    let f = base.join("abs.tar.gz");
    std::fs::write(&f, build_raw_tar_gz(b"/etc/evil", tar::EntryType::Regular, None, b"x")).unwrap();
    let d = base.join("out2");
    std::fs::create_dir_all(&d).unwrap();
    assert!(extract_archive(&f, &d, Archive::TarGz, "bin", MAX_UNPACKED_BYTES).is_err());

    // 3. Tar with symlink escaping root
    let f = base.join("sym.tar.gz");
    std::fs::write(&f, build_raw_tar_gz(b"a/link", tar::EntryType::Symlink, Some(b"../../outside"), b"")).unwrap();
    let d = base.join("out3");
    std::fs::create_dir_all(&d).unwrap();
    assert!(extract_archive(&f, &d, Archive::TarGz, "bin", MAX_UNPACKED_BYTES).is_err());

    // 4. Tar exceeding unpacked size limit
    let f = base.join("bomb.tar.gz");
    std::fs::write(&f, make_tar_gz(&[("bin", &vec![0u8; 2048], 0o755)])).unwrap();
    let d = base.join("out4");
    std::fs::create_dir_all(&d).unwrap();
    assert!(extract_archive(&f, &d, Archive::TarGz, "bin", 512).is_err());

    // 5. Zip with `../escape`
    let f = base.join("dotdot.zip");
    std::fs::write(&f, make_zip(&[("../escape", b"x", 0o644)])).unwrap();
    let d = base.join("out5");
    std::fs::create_dir_all(&d).unwrap();
    assert!(extract_archive(&f, &d, Archive::Zip, "bin", MAX_UNPACKED_BYTES).is_err());

    // 6. Zip with symlink escaping root
    let f = base.join("sym.zip");
    {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut z = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default().unix_permissions(0o120777);
        z.start_file("sub/link", opts).unwrap();
        z.write_all(b"../../etc/passwd").unwrap();
        let bytes = z.finish().unwrap().into_inner();
        std::fs::write(&f, bytes).unwrap();
    }
    let d = base.join("out6");
    std::fs::create_dir_all(&d).unwrap();
    assert!(extract_archive(&f, &d, Archive::Zip, "bin", MAX_UNPACKED_BYTES).is_err());

    // 7. Zip exceeding unpacked size limit
    let f = base.join("bomb.zip");
    std::fs::write(&f, make_zip(&[("bin", &vec![0u8; 2048], 0o755)])).unwrap();
    let d = base.join("out7");
    std::fs::create_dir_all(&d).unwrap();
    assert!(extract_archive(&f, &d, Archive::Zip, "bin", 512).is_err());

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[tokio::test]
async fn npm_install_with_fake_npm_and_node_on_injected_path() {
    let base = temp_dir("fake-npm");
    let data = base.join("data");
    let tools = base.join("tools");

    let fake_node = write_executable(&tools, "node", "#!/bin/sh\necho node \"$@\"\n");
    write_executable(
        &tools,
        "npm",
        r#"#!/bin/sh
set -e
if [ "$1" != "install" ] || [ "$2" != "--ignore-scripts" ] || [ "$3" != "--no-audit" ] || [ "$4" != "--no-fund" ] || [ "$5" != "--omit=dev" ]; then
  echo "unexpected npm args: $*" >&2
  exit 2
fi
PATH="/bin:/usr/bin:$PATH"
mkdir -p node_modules/@acme/lang-srv/lib node_modules/helper-pkg
printf '{"name":"@acme/lang-srv","bin":{"acme-lsp":"./lib/cli.mjs"}}' > node_modules/@acme/lang-srv/package.json
printf 'console.log("ok");\n' > node_modules/@acme/lang-srv/lib/cli.mjs
printf '{"name":"helper-pkg","bin":"helper.js"}' > node_modules/helper-pkg/package.json
printf 'console.log("helper");\n' > node_modules/helper-pkg/helper.js
"#,
    );

    write_ext_manifest(
        &data,
        "lang-ts",
        true,
        json!([
            {
                "id": "acme-lsp",
                "name": "Acme LSP",
                "languages": [{"id": "acme", "extensions": [".ac"]}],
                "command": {"program": "acme-lsp", "args": ["--stdio"]},
                "install": {
                    "npm": {
                        "packages": { "@acme/lang-srv": "2.1.0", "helper-pkg": "1.0.0" },
                        "bin": "acme-lsp"
                    }
                }
            },
            {
                "id": "helper-lsp",
                "name": "Helper LSP",
                "languages": [{"id": "helper", "extensions": [".hlp"]}],
                "command": {"program": "helper-pkg"},
                "install": {
                    "npm": {
                        "packages": { "helper-pkg": "1.0.0" },
                        "bin": "helper-pkg"
                    }
                }
            }
        ]),
    );

    let injected = tools.as_os_str();
    install_server_inner(&data, "lang-ts", "acme-lsp", Some(injected), Some("macos-aarch64"))
        .await
        .unwrap();
    let launched = launch_inner(&data, "lang-ts", "acme-lsp", &base, Some(injected)).await.unwrap();
    assert_eq!(launched.program, fake_node);
    assert_eq!(
        launched.args,
        vec![
            server_dir(&data, "lang-ts", "acme-lsp")
                .join("node_modules/@acme/lang-srv/lib/cli.mjs")
                .into_os_string(),
            OsString::from("--stdio")
        ]
    );
    assert_eq!(launched.env, vec![(OsString::from("PATH"), injected.to_os_string())]);

    let list = list_servers_inner(&data, Some(injected), Some("macos-aarch64")).await.unwrap();
    assert_eq!(
        list[0].source,
        ServerSource::Installed { version: "@acme/lang-srv@2.1.0, helper-pkg@1.0.0".into(), outdated: false }
    );

    // String `bin` field form
    install_server_inner(&data, "lang-ts", "helper-lsp", Some(injected), Some("macos-aarch64"))
        .await
        .unwrap();
    let launched = launch_inner(&data, "lang-ts", "helper-lsp", &base, Some(injected)).await.unwrap();
    assert_eq!(launched.program, fake_node);
    assert_eq!(
        launched.args,
        vec![server_dir(&data, "lang-ts", "helper-lsp")
            .join("node_modules/helper-pkg/helper.js")
            .into_os_string()]
    );

    // Failing npm propagates stderr tail
    write_executable(&tools, "npm", "#!/bin/sh\necho 'E404 not found in registry' >&2\nexit 1\n");
    let err = install_server_inner(&data, "lang-ts", "acme-lsp", Some(injected), Some("macos-aarch64"))
        .await
        .unwrap_err();
    assert!(err.message.contains("E404 not found in registry"));

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[tokio::test]
async fn go_install_with_fake_go_on_injected_path() {
    let base = temp_dir("fake-go");
    let data = base.join("data");
    let tools = base.join("tools");

    write_executable(
        &tools,
        "go",
        r#"#!/bin/sh
set -e
if [ "$1" != "install" ] || [ "$2" != "golang.org/x/tools/gopls@v0.18.1" ] || [ -z "$GOBIN" ]; then
  echo "bad go args: $* GOBIN=$GOBIN" >&2
  exit 2
fi
PATH="/bin:/usr/bin:$PATH"
printf '#!/bin/sh\necho gopls\n' > "$GOBIN/gopls"
chmod +x "$GOBIN/gopls"
"#,
    );

    write_ext_manifest(
        &data,
        "lang-go",
        true,
        json!([{
            "id": "gopls",
            "name": "gopls",
            "languages": [{"id": "go", "extensions": [".go"]}],
            "command": {"program": "gopls", "args": ["serve"]},
            "install": {
                "go": { "module": "golang.org/x/tools/gopls", "version": "v0.18.1", "bin": "gopls" }
            }
        }]),
    );

    let injected = tools.as_os_str();
    install_server_inner(&data, "lang-go", "gopls", Some(injected), Some("macos-aarch64"))
        .await
        .unwrap();
    let launched = launch_inner(&data, "lang-go", "gopls", &base, Some(injected)).await.unwrap();
    assert_eq!(launched.program, server_dir(&data, "lang-go", "gopls").join("bin/gopls"));
    assert_eq!(launched.args, vec![OsString::from("serve")]);

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn windows_pathext_and_npm_cmd_shim_unwrapping() {
    let base = temp_dir("win-cmd");
    let dir = base.join("npm-global");
    let cli = dir.join("node_modules/ts-ls/lib/cli.mjs");
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(&cli, "console.log('hi');").unwrap();
    let node_exe = dir.join("node.exe");
    std::fs::write(&node_exe, "mz").unwrap();

    // Standard npm .cmd shim
    let shim = dir.join("ts-ls.cmd");
    std::fs::write(
        &shim,
        "@ECHO off\r\nendLocal & \"%_prog%\"  \"%dp0%\\node_modules\\ts-ls\\lib\\cli.mjs\" %*\r\n",
    )
    .unwrap();

    // Generic .bat file
    let bat = dir.join("custom.bat");
    std::fs::write(&bat, "@echo off\r\necho hello\r\n").unwrap();

    // Sibling .exe vs .cmd: PATHEXT prefers .exe before .cmd
    std::fs::write(dir.join("both.exe"), "mz").unwrap();
    std::fs::write(dir.join("both.cmd"), "@echo off").unwrap();
    let cands = candidates_on_path_with("both", Some(dir.as_os_str()), true, Some(".COM;.EXE;.BAT;.CMD"));
    assert_eq!(cands[0], dir.join("both.exe"));

    // Unwraps npm .cmd shim to node.exe <cli.mjs> (no cmd.exe /c!)
    let (prog, args) = resolve_windows_command(shim, &[OsString::from("--stdio")], Some(dir.as_os_str()), true);
    assert_eq!(prog, node_exe);
    assert_eq!(args, vec![cli.into_os_string(), OsString::from("--stdio")]);

    // Generic .bat falls back to cmd.exe /D /C
    let (prog, args) = resolve_windows_command(bat.clone(), &[OsString::from("--x")], Some(dir.as_os_str()), true);
    assert_eq!(prog, PathBuf::from("cmd.exe"));
    assert_eq!(
        args,
        vec![OsString::from("/D"), OsString::from("/C"), bat.into_os_string(), OsString::from("--x")]
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn rejects_concurrent_install_for_same_server_only() {
    let base = temp_dir("in-flight");
    let data = base.join("data");
    write_ext_manifest(
        &data,
        "lang-x",
        true,
        json!([
            {
                "id": "srv-a",
                "name": "A",
                "languages": [{"id": "a", "extensions": [".a"]}],
                "command": {"program": "a"},
                "install": { "go": { "module": "example.com/a", "version": "v1.0.0", "bin": "a" } }
            },
            {
                "id": "srv-b",
                "name": "B",
                "languages": [{"id": "b", "extensions": [".b"]}],
                "command": {"program": "b"},
                "install": { "go": { "module": "example.com/b", "version": "v1.0.0", "bin": "b" } }
            }
        ]),
    );

    let _hold = InFlightGuard::acquire(&data, "lang-x", "srv-a").unwrap();
    let err = install_server_inner(&data, "lang-x", "srv-a", None, Some("macos-aarch64"))
        .await
        .unwrap_err();
    assert_eq!(err.kind, "conflict");

    // Different server in the same extension is NOT blocked by srv-a's lock (fails with missing go, not conflict)
    let err_b = install_server_inner(&data, "lang-x", "srv-b", None, Some("macos-aarch64"))
        .await
        .unwrap_err();
    assert_eq!(err_b.kind, "not_found");

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn ext_uninstall_removes_extension_language_servers() {
    let base = temp_dir("ext-uninstall");
    let dirs = Dirs { config: base.join("config"), data: base.join("data") };
    let handle = tokio::runtime::Handle::current();
    let core = Core::new(dirs.clone(), "0.3.0", Arc::<Recorder>::default(), handle, Options::default());

    write_ext_manifest(
        &dirs.data,
        "lang-demo",
        true,
        json!([{
            "id": "demo-ls",
            "name": "Demo",
            "languages": [{"id": "demo", "extensions": [".dm"]}],
            "command": {"program": "demo-ls"}
        }]),
    );
    let ls_dir = server_dir(&dirs.data, "lang-demo", "demo-ls");
    std::fs::create_dir_all(&ls_dir).unwrap();
    std::fs::write(ls_dir.join("demo-ls"), b"bin").unwrap();

    // Uninstalling the extension cleans up <data>/language-servers/lang-demo
    ext_uninstall(&core, "lang-demo".into()).await.unwrap();
    assert!(!dirs.data.join("extensions/lang-demo").exists());
    assert!(!servers_root(&dirs.data).join("lang-demo").exists());

    // Uninstalling an extension with no language-servers dir also succeeds
    write_ext_manifest(&dirs.data, "lang-empty", true, json!([]));
    ext_uninstall(&core, "lang-empty".into()).await.unwrap();
    assert!(!dirs.data.join("extensions/lang-empty").exists());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn validates_download_args_limits_and_nul() {
    let good_hash = sha256_hex(b"hello");
    let make_spec = |id: &str, args: Value| {
        json!({
            "id": id,
            "name": id,
            "languages": [{"id": "java", "extensions": [".java"]}],
            "command": {"program": "jdtls"},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": {
                        "macos-aarch64": {
                            "url": "https://example.com/a.zip",
                            "sha256": good_hash,
                            "size": 5,
                            "archive": "zip",
                            "bin": "bin/java",
                            "args": args
                        }
                    }
                }
            }
        })
    };

    let mut contributes = Map::new();
    contributes.insert(
        KIND.into(),
        json!([
            // valid: exactly 64 args of <= 1024 bytes
            make_spec("valid-args", json!(vec!["x".repeat(1024); 64])),
            // invalid: 65 args
            make_spec("too-many-args", json!(vec!["a"; 65])),
            // invalid: arg > 1024 bytes
            make_spec("arg-too-long", json!(["x".repeat(1025)])),
            // invalid: NUL byte
            make_spec("arg-nul", json!(["foo\0bar"])),
        ]),
    );
    let specs = parse_specs("lsp-java", &contributes);
    let ids: Vec<&str> = specs.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["valid-args"]);
}

#[test]
fn expand_arg_is_single_pass_and_preserves_os_str() {
    // Path containing `{cache}` must not be expanded again when replacing `{dir}`.
    let dir = PathBuf::from("/tmp/{cache}/srv");
    let cache = PathBuf::from("/tmp/{dir}/cache");

    let (expanded, used_cache) = expand_arg("-javaagent:{dir}/lombok.jar", &dir, &cache);
    assert!(!used_cache);
    assert_eq!(expanded, OsString::from("-javaagent:/tmp/{cache}/srv/lombok.jar"));

    let (expanded, used_cache) = expand_arg("{dir}:{cache}:{dir}", &dir, &cache);
    assert!(used_cache);
    assert_eq!(expanded, OsString::from("/tmp/{cache}/srv:/tmp/{dir}/cache:/tmp/{cache}/srv"));

    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let non_utf8_dir = PathBuf::from(OsString::from_vec(b"/tmp/dir-\xff".to_vec()));
        let (expanded, used_cache) = expand_arg("-jar={dir}/a.jar", &non_utf8_dir, &cache);
        assert!(!used_cache);
        assert_eq!(expanded.as_bytes(), b"-jar=/tmp/dir-\xff/a.jar");
    }
}

#[tokio::test]
async fn download_args_expand_placeholders_manage_cache_and_preserve_legacy_installed() {
    let base = temp_dir("download-args");
    let data = base.join("data");
    let bin_dir = base.join("path-bin");
    let root_a = base.join("proj-a");
    let root_b = base.join("proj-b");
    std::fs::create_dir_all(&root_a).unwrap();
    std::fs::create_dir_all(&root_b).unwrap();

    #[cfg(unix)]
    let path_bin = write_executable(&bin_dir, "jdtls", "#!/bin/sh\necho path-jdtls\n");

    let zip_v1 = make_zip(&[
        ("[Content_Types].xml", b"<Types/>", 0o644),
        ("extension/jre/bin/java", b"#!/bin/sh\necho java-v1\n", 0o755),
        ("extension/jre/lib/jspawnhelper", b"#!/bin/sh\necho helper\n", 0o755),
    ]);
    let zip_v2 = make_zip(&[
        ("[Content_Types].xml", b"<Types/>", 0o644),
        ("extension/jre/bin/java", b"#!/bin/sh\necho java-v2\n", 0o755),
    ]);
    let (url_base, server_task) = serve_bytes(vec![
        ("v1.vsix".into(), zip_v1.clone()),
        ("v2.vsix".into(), zip_v2.clone()),
    ])
    .await;

    let plat = "macos-aarch64";
    write_ext_manifest(
        &data,
        "lsp-java",
        true,
        json!([{
            "id": "jdtls",
            "name": "JDT LS",
            "languages": [{"id": "java", "extensions": [".java"]}],
            "command": {"program": "jdtls", "args": ["--from-path"]},
            "install": {
                "download": {
                    "version": "1.0.0",
                    "targets": {
                        plat: {
                            "url": format!("{url_base}/v1.vsix"),
                            "sha256": sha256_hex(&zip_v1),
                            "size": zip_v1.len(),
                            "archive": "zip",
                            "bin": "extension/jre/bin/java",
                            "args": [
                                "-javaagent:{dir}/lombok.jar",
                                "-configuration",
                                "{cache}/config",
                                "-data",
                                "{cache}/data"
                            ]
                        }
                    }
                }
            }
        }]),
    );

    // Before installing own copy: PATH program always uses command.args, never download target args.
    #[cfg(unix)]
    {
        let launched = launch_inner(&data, "lsp-java", "jdtls", &root_a, Some(bin_dir.as_os_str()))
            .await
            .unwrap();
        assert_eq!(launched.program, path_bin);
        assert_eq!(launched.args, vec![OsString::from("--from-path")]);
        assert!(!server_cache_dir(&data, "lsp-java", "jdtls").exists());
    }

    // Install v1 (also checks `[Content_Types].xml` and unix mode preservation on `jspawnhelper`).
    install_server_inner(&data, "lsp-java", "jdtls", None, Some(plat)).await.unwrap();
    let srv_dir = server_dir(&data, "lsp-java", "jdtls");
    assert!(srv_dir.join("[Content_Types].xml").is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(srv_dir.join("extension/jre/lib/jspawnhelper"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o111, 0, "jspawnhelper must stay executable");
    }

    // Launch for root_a vs root_b: replaces command.args, expands {dir}/{cache}, distinct cache dirs.
    let launch_a = launch_inner(&data, "lsp-java", "jdtls", &root_a, None).await.unwrap();
    let launch_b = launch_inner(&data, "lsp-java", "jdtls", &root_b, None).await.unwrap();
    let cache_a = project_cache_dir(&data, "lsp-java", "jdtls", &root_a);
    let cache_b = project_cache_dir(&data, "lsp-java", "jdtls", &root_b);
    assert_ne!(cache_a, cache_b);
    assert!(cache_a.is_dir());
    assert!(cache_b.is_dir());
    assert_eq!(launch_a.program, srv_dir.join("extension/jre/bin/java"));
    assert_eq!(
        launch_a.args,
        vec![
            OsString::from(format!("-javaagent:{}/lombok.jar", srv_dir.display())),
            OsString::from("-configuration"),
            OsString::from(format!("{}/config", cache_a.display())),
            OsString::from("-data"),
            OsString::from(format!("{}/data", cache_a.display())),
        ]
    );
    assert_eq!(launch_b.args[4], OsString::from(format!("{}/data", cache_b.display())));

    // Updating manifest without reinstalling keeps the installed v1's persisted args.
    write_ext_manifest(
        &data,
        "lsp-java",
        true,
        json!([{
            "id": "jdtls",
            "name": "JDT LS",
            "languages": [{"id": "java", "extensions": [".java"]}],
            "command": {"program": "jdtls", "args": ["--from-path"]},
            "install": {
                "download": {
                    "version": "2.0.0",
                    "targets": {
                        plat: {
                            "url": format!("{url_base}/v2.vsix"),
                            "sha256": sha256_hex(&zip_v2),
                            "size": zip_v2.len(),
                            "archive": "zip",
                            "bin": "extension/jre/bin/java",
                            "args": ["-Dver=2", "{dir}/only"]
                        }
                    }
                }
            }
        }]),
    );
    let still_v1 = launch_inner(&data, "lsp-java", "jdtls", &root_a, None).await.unwrap();
    assert_eq!(still_v1.args[0], OsString::from(format!("-javaagent:{}/lombok.jar", srv_dir.display())));

    // Installing v2 clears the old cache; launching v2 without `{cache}` does NOT recreate cache dir.
    install_server_inner(&data, "lsp-java", "jdtls", None, Some(plat)).await.unwrap();
    assert!(!server_cache_dir(&data, "lsp-java", "jdtls").exists());
    let launch_v2 = launch_inner(&data, "lsp-java", "jdtls", &root_a, None).await.unwrap();
    assert_eq!(
        launch_v2.args,
        vec![OsString::from("-Dver=2"), OsString::from(format!("{}/only", srv_dir.display()))]
    );
    assert!(!server_cache_dir(&data, "lsp-java", "jdtls").exists());

    // Old installed.json without `args` field still works and falls back to `command.args`.
    std::fs::write(
        srv_dir.join(INSTALLED_FILE),
        r#"{"version":"1.0.0","kind":{"bin":{"path":"extension/jre/bin/java"}}}"#,
    )
    .unwrap();
    let legacy = launch_inner(&data, "lsp-java", "jdtls", &root_a, None).await.unwrap();
    assert_eq!(legacy.args, vec![OsString::from("--from-path")]);

    // Server uninstall removes its cache.
    std::fs::create_dir_all(&cache_a).unwrap();
    uninstall_server_inner(&data, "lsp-java", "jdtls").unwrap();
    assert!(!server_cache_dir(&data, "lsp-java", "jdtls").exists());

    // Extension uninstall removes the extension's cache folder too.
    let dirs = Dirs { config: base.join("config"), data: data.clone() };
    let core = Core::new(dirs, "0.3.4", Arc::<Recorder>::default(), tokio::runtime::Handle::current(), Options::default());
    std::fs::create_dir_all(&cache_b).unwrap();
    ext_uninstall(&core, "lsp-java".into()).await.unwrap();
    assert!(!cache_root(&data).join("lsp-java").exists());

    server_task.abort();
    let _ = std::fs::remove_dir_all(&base);
}
