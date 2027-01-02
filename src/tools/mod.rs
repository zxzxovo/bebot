pub mod history;
pub mod image;
pub mod memory;
pub mod routine;
pub mod web;

use std::sync::Arc;

use crate::core::llm::LlmGateway;
use crate::core::media::MediaStore;
use crate::core::tool::ToolRegistry;
use crate::db::Db;

pub fn build_default_registry(db: Db, llm: Arc<dyn LlmGateway>, media: MediaStore) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(web::WebSearchTool::new()));
    registry.register(Arc::new(web::WebFetchTool::new()));
    registry.register(Arc::new(history::SearchChatHistory(db.clone())));
    registry.register(Arc::new(history::SummarizeChatHistory { db: db.clone(), llm: llm.clone(), media: media.clone() }));
    registry.register(Arc::new(image::GenerateImageTool::new(llm, media)));
    registry.register(Arc::new(memory::SearchMemoryTool::new(db.clone())));
    registry.register(Arc::new(memory::SaveMemoryTool::new(db.clone())));
    registry.register(Arc::new(routine::CreateRoutineTool::new(db.clone())));
    registry.register(Arc::new(routine::ListRoutinesTool::new(db.clone())));
    registry.register(Arc::new(routine::DeleteRoutineTool::new(db)));
    registry
}
