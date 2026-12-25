//! Named accounts per agent (`baton_core::profiles`).

use std::future::Future;

use baton_core::{ops, profiles::Profile};

use super::Admin;

impl Admin {
    pub fn create_profile(
        &self,
        agent_id: String,
        name: String,
    ) -> impl Future<Output = Result<Profile, String>> + Send + 'static {
        self.block(|e| e, move |core| ops::create_profile(core, &agent_id, &name).map_err(|e| e.message))
    }

    pub fn rename_profile(
        &self,
        id: String,
        name: String,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        self.block(|e| e, move |core| ops::rename_profile(core, &id, &name).map_err(|e| e.message))
    }

    pub fn delete_profile(
        &self,
        agent_id: String,
        id: String,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        self.run(|e| e, move |core| async move {
            ops::delete_profile(&core, &agent_id, &id).await.map_err(|e| e.message)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::{Backend, Dirs};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("baton-admin-acct-{name}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn dirs(&self) -> Dirs {
            Dirs { config: self.0.join("config"), data: self.0.join("data") }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn create_rename_and_delete_profile() {
        let tmp = TempDir::new("crud");
        let (backend, _rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();
        let admin = backend.admin();

        let created = futures_executor::block_on(admin.create_profile("claude".into(), "회사".into())).unwrap();
        assert_eq!(created.agent_id, "claude");
        assert_eq!(created.name, "회사");
        assert!(created.home.is_none());
        assert_eq!(backend.list_profiles().len(), 1);

        futures_executor::block_on(admin.rename_profile(created.id.clone(), "개인".into())).unwrap();
        assert_eq!(backend.list_profiles()[0].name, "개인");

        futures_executor::block_on(admin.delete_profile("claude".into(), created.id)).unwrap();
        assert!(backend.list_profiles().is_empty());
    }
}
