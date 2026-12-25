use api::*;
pub use bc_api as api;
pub use bc_storage::{Git, Memory, MemoryRemote};
pub fn dispatch(store: &mut dyn Storage, request: Request) -> Answer {
    let snapshot = store.load()?;
    bc_core::execute(&snapshot, request, |effect| Completion {
        result: match effect {
            Effect::Sync => store.sync(),
            Effect::Commit(event) => store.commit(&event),
        },
    })
}

mod client;
pub use client::*;
