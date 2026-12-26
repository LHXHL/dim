use dim_agent_capabilities::file_storage::FileStorage;
pub use dim_agent_capabilities::file_storage::plugin_files::{
    ListRequest, MAX_TEXT_RECORD_BYTES, MAX_WHOLE_FILE_BYTES, NameRequest, PAGE_BYTES,
    PluginFileEntry, PluginFileError, PluginFiles, Read, ReadReply, WithLock, WithLockChange,
    WriteRequestBytes,
};
use dim_agent_runtime::Names;
use rutis::Ctx;
use rutis::host::{BoxFuture, CtxHost, DynPlugin, Effect, Key, TypeKey};
use std::sync::Arc;

#[derive(Clone)]
pub struct PluginFilesPlugin {
    root: usize,
    storage: Key<FileStorage>,
}
impl PluginFilesPlugin {
    pub fn new(names: &Names<'_>, root: usize) -> rutis::Result<Self> {
        Ok(Self {
            root,
            storage: names.key()?,
        })
    }
}
impl DynPlugin for PluginFilesPlugin {
    fn name(&self) -> &str {
        "PluginFiles"
    }
    fn injects(&self) -> Vec<TypeKey> {
        vec![self.storage.erase()]
    }
    fn apply<'a>(&'a self, ctx: &'a Ctx) -> BoxFuture<'a, rutis::Result<Effect>> {
        Box::pin(async move {
            let storage = ctx.require_at(&self.storage)?;
            let service = Arc::new(PluginFiles::new(storage, self.root));
            let owner = service.clone();
            ctx.effect(move || async move {
                dim_agent_capabilities::file_storage::plugin_files::quiesce(&owner).await;
                Ok(())
            })?;
            ctx.provide_as::<PluginFiles>(service)?;
            Ok(Effect::Done)
        })
    }
}
