//! Extensions with data only: themes and grammars (`baton_core::extensions`).

use std::future::Future;

use baton_core::{
    extensions::{self, InstalledExtension, Registry},
    lang_servers::{self, ServerStatus},
};

use super::Admin;

impl Admin {
    /// The list at an https address or an absolute local path of an `index.json`.
    pub fn fetch_registry(&self, url: String) -> impl Future<Output = Result<Registry, String>> + Send + use<> {
        self.run(|stopped| stopped, |_| async move { extensions::ext_fetch_registry(url).await.map_err(|e| e.message) })
    }

    /// Installs an extension of that registry, or replaces the version that is there.
    pub fn install_extension(&self, url: String, id: String) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.run(
            |stopped| stopped,
            |core| async move {
                extensions::ext_install(&core, core.version().to_owned(), url, id)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.message)
            },
        )
    }

    pub fn uninstall_extension(&self, id: String) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.run(|stopped| stopped, |core| async move { extensions::ext_uninstall(&core, id).await.map_err(|e| e.message) })
    }

    pub fn enable_extension(&self, id: String, enabled: bool) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.run(
            |stopped| stopped,
            move |core| async move { extensions::ext_set_enabled(&core, id, enabled).await.map_err(|e| e.message) },
        )
    }

    pub fn installed_extensions(&self) -> impl Future<Output = Result<Vec<InstalledExtension>, String>> + Send + use<> {
        self.run(|stopped| stopped, |core| async move { extensions::ext_list_installed(&core).await.map_err(|e| e.message) })
    }

    /// Reads one UTF-8 file from an installed extension (capped by core at 1 MB).
    pub fn read_extension_file(&self, id: String, path: String) -> impl Future<Output = Result<String, String>> + Send + use<> {
        self.run(|stopped| stopped, |core| async move { extensions::ext_read_file(&core, id, path).await.map_err(|e| e.message) })
    }

    /// The language servers of all installed extensions.
    pub fn language_servers(&self) -> impl Future<Output = Result<Vec<ServerStatus>, String>> + Send + use<> {
        self.run(|stopped| stopped, |core| async move { lang_servers::list_servers(&core).await.map_err(|e| e.message) })
    }

    pub fn install_language_server(&self, extension: String, server: String) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.run(
            |stopped| stopped,
            |core| async move { lang_servers::install_server(&core, extension, server).await.map_err(|e| e.message) },
        )
    }

    pub fn uninstall_language_server(&self, extension: String, server: String) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.run(
            |stopped| stopped,
            |core| async move { lang_servers::uninstall_server(&core, extension, server).await.map_err(|e| e.message) },
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::Backend;
    use baton_core::Dirs;

    /// Refuses extensions requiring a newer Baton while installing the repo's own entries at 0.3.4.
    #[test]
    fn checks_minimum_baton_version() {
        let root = std::env::temp_dir().join(format!("baton-admin-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let registry = root.join("registry");
        std::fs::create_dir_all(registry.join("theme-nord")).unwrap();
        let source = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../extensions");
        std::fs::copy(format!("{source}/theme-nord/extension.json"), registry.join("theme-nord/extension.json")).unwrap();
        let mut index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(format!("{source}/index.json")).unwrap()).unwrap();
        for entry in index["extensions"].as_array_mut().unwrap() {
            entry["baton"] = "99.0.0".into();
        }
        let future_url = registry.join("index.json");
        std::fs::write(&future_url, index.to_string()).unwrap();
        let future_url = future_url.to_str().unwrap().to_owned();
        let repo_url = format!("{source}/index.json");

        let dirs = Dirs { config: root.join("config"), data: root.join("data") };
        let (backend, _events) = Backend::start(dirs, "0.3.4").unwrap();
        let admin = backend.admin();
        futures_executor::block_on(async {
            assert!(admin.fetch_registry(future_url.clone()).await.unwrap().extensions.iter().any(|e| e.id == "theme-nord"));
            let err = admin.install_extension(future_url, "theme-nord".into()).await.unwrap_err();
            assert_eq!(err, "이 확장은 Baton 99.0.0 이상이 필요해요.");

            admin.install_extension(repo_url, "theme-nord".into()).await.unwrap();
            let raw = admin.read_extension_file("theme-nord".into(), "extension.json".into()).await.unwrap();
            assert!(raw.contains("\"theme-nord\""));
            admin.enable_extension("theme-nord".into(), false).await.unwrap();
            let installed = admin.installed_extensions().await.unwrap();
            assert_eq!(installed.iter().map(|e| (e.manifest.id.as_str(), e.enabled)).collect::<Vec<_>>(), [("theme-nord", false)]);
            admin.uninstall_extension("theme-nord".into()).await.unwrap();
            assert!(admin.installed_extensions().await.unwrap().is_empty());
        });
        backend.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}
