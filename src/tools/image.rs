use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::core::llm::LlmGateway;
use crate::core::media::MediaStore;
use crate::core::tool::{
    Tool, ToolConfig, ToolConfigField, ToolContext, ToolOutput, truncate_chars,
};
use crate::db::soul::TOOL_GENERATE_IMAGE;
use crate::error::{AppError, AppResult};

const DEFAULT_SIZE: &str = "1024x1024";
const SIZE_OPTIONS: &[(&str, &str)] = &[
    ("1024x1024", "方形 1024×1024"),
    ("1792x1024", "横版 1792×1024"),
    ("1024x1792", "竖版 1024×1792"),
];

pub struct GenerateImageTool {
    llm: Arc<dyn LlmGateway>,
    media: MediaStore,
}

impl GenerateImageTool {
    pub fn new(llm: Arc<dyn LlmGateway>, media: MediaStore) -> Self {
        Self { llm, media }
    }
}

#[async_trait]
impl Tool for GenerateImageTool {
    fn name(&self) -> &'static str {
        "generate_image"
    }

    fn label(&self) -> &'static str {
        "图片生成"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_GENERATE_IMAGE
    }

    fn description(&self) -> &'static str {
        "根据画面描述生成一张图片并保存为可展示的媒体文件。当用户让你画图、出配图、生成海报或插画时调用。生成的图片会随回复自动附上，最终回复不必重复图片地址。"
    }

    fn config_fields(&self) -> Vec<ToolConfigField> {
        vec![
            ToolConfigField::select(
                "default_size",
                "默认图片尺寸",
                DEFAULT_SIZE,
                SIZE_OPTIONS,
                "用户没有指定尺寸时使用的图片尺寸。横版适合风景与海报，竖版适合立绘与手机壁纸。",
            ),
            ToolConfigField::toggle(
                "reply_to_original",
                "发图时回复原消息",
                true,
                "开启后，回复中包含生成的图片时会引用用户的原消息；关闭则作为普通新消息发送。",
            ),
        ]
    }

    fn config_prompt(&self, config: &ToolConfig) -> Option<String> {
        let size = config.text("default_size").unwrap_or(DEFAULT_SIZE);
        let reply = config.bool("reply_to_original").unwrap_or(true);
        Some(format!(
            "默认尺寸 {size}，指定尺寸时以用户的要求为准；发送生成的图片时{}。重试与回退由图片生成角色处理，失败后不要自行重复调用。",
            if reply {
                "会引用原消息回复"
            } else {
                "不引用原消息"
            }
        ))
    }

    fn parameters_schema(&self, config: &ToolConfig) -> Value {
        let default_size = config.text("default_size").unwrap_or(DEFAULT_SIZE);
        json!({
            "type": "object",
            "properties": {
                "prompt": {
                    "type": "string",
                    "description": "清晰、有画面细节的生图提示词"
                },
                "size": {
                    "type": "string",
                    "description": format!("图片尺寸，如 1024x1024、1792x1024 或 1024x1792（可选，默认 {default_size}；用户指定了尺寸时按用户要求传入）")
                }
            },
            "required": ["prompt"]
        })
    }

    async fn execute(
        &self,
        _ctx: &ToolContext,
        config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput> {
        let prompt = input
            .get("prompt")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少生图描述 prompt".to_string()))?;
        let size = input
            .get("size")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| config.text("default_size"))
            .unwrap_or(DEFAULT_SIZE);
        let generated = self.llm.generate_image(prompt, Some(size)).await?;
        let image = self
            .media
            .save_generated_image(&generated.bytes, &generated.mime_type)?;
        let file_path = self
            .media
            .path_for(&image)
            .ok_or_else(|| AppError::Internal("无法读取生成的图片".to_string()))?;
        let filename = image.filename;
        let api_url = image.url;
        let alt = truncate_chars(prompt, 32).replace(['[', ']'], "");
        let markdown_image = format!("![{alt}]({api_url})");

        Ok(ToolOutput {
            content_for_llm: json!({
                "ok": true,
                "url": api_url,
                "markdown_image": markdown_image,
                "revised_prompt": generated.revised_prompt,
                "note": "图片会随回复自动附上，不要重复图片地址。"
            }),
            summary: format!("生成图片「{}」", truncate_chars(prompt, 34)),
            result_snippet: format!("已保存 {filename}（{} KB）", generated.bytes.len() / 1024),
            media_paths: vec![file_path.to_string_lossy().to_string()],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::core::llm::{GeneratedImage, LlmRequest, LlmStream, LlmTurnOutput};
    use crate::db::ProviderRecord;

    /// Succeeds only after `failures_left` upstream errors; records each attempted call.
    struct FlakyImageGateway {
        failures_left: AtomicUsize,
        calls: AtomicUsize,
        sizes: std::sync::Mutex<Vec<String>>,
    }

    impl FlakyImageGateway {
        fn new(failures: usize) -> Self {
            Self {
                failures_left: AtomicUsize::new(failures),
                calls: AtomicUsize::new(0),
                sizes: std::sync::Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl LlmGateway for FlakyImageGateway {
        async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
            Err(AppError::BadRequest("not used".to_string()))
        }

        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
            Ok(String::new())
        }

        async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
            Ok(LlmTurnOutput::default())
        }

        async fn generate_image(
            &self,
            _prompt: &str,
            size: Option<&str>,
        ) -> AppResult<GeneratedImage> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.sizes
                .lock()
                .unwrap()
                .push(size.unwrap_or_default().to_string());
            let left = self.failures_left.load(Ordering::SeqCst);
            if left > 0 {
                self.failures_left.fetch_sub(1, Ordering::SeqCst);
                return Err(AppError::Upstream("临时错误".to_string()));
            }
            Ok(GeneratedImage {
                bytes: vec![1, 2, 3, 4],
                mime_type: "image/png".to_string(),
                revised_prompt: None,
            })
        }

        async fn test_provider(&self, _provider: &ProviderRecord) -> AppResult<String> {
            Ok("ok".to_string())
        }
    }

    fn test_ctx() -> ToolContext {
        ToolContext {
            conversation_id: "c1".to_string(),
            conversation_title: "测试".to_string(),
            channel: crate::types::ChannelKind::Web,
            is_group: false,
            speaker_name: "你".to_string(),
            speaker_handle: None,
            invocation_source: crate::core::tool::ToolInvocationSource::Chat,
        }
    }

    fn image_tool(gateway: Arc<FlakyImageGateway>) -> (GenerateImageTool, MediaStore) {
        let dir = std::env::temp_dir().join(format!(
            "bebot-image-tool-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let media = MediaStore::new(dir);
        (GenerateImageTool::new(gateway, media.clone()), media)
    }

    fn config(retries: i64, size: &str) -> ToolConfig {
        ToolConfig::from_value(&json!({
            "retries": retries,
            "default_size": size,
            "reply_to_original": true,
        }))
    }

    #[tokio::test]
    async fn generation_uses_default_size_and_shares_stored_images() {
        let gateway = Arc::new(FlakyImageGateway::new(0));
        let (tool, media) = image_tool(gateway.clone());
        let uploaded = media
            .save_image(&[1, 2, 3, 4], Some("image/png"), Some("upload.png"))
            .unwrap();
        let uploaded_path = media.path_for(&uploaded).unwrap();

        let out = tool
            .execute(
                &test_ctx(),
                &config(3, "1792x1024"),
                json!({ "prompt": "一只橘猫" }),
            )
            .await
            .unwrap();

        assert_eq!(gateway.calls.load(Ordering::SeqCst), 1);
        assert_eq!(gateway.sizes.lock().unwrap().as_slice(), ["1792x1024"]);
        assert_eq!(out.content_for_llm["url"], uploaded.url.as_str());
        assert_eq!(
            out.content_for_llm["markdown_image"],
            format!("![一只橘猫]({})", uploaded.url)
        );
        assert_eq!(out.media_paths, [uploaded_path.to_string_lossy()]);
        assert_eq!(std::fs::read_dir(media.dir()).unwrap().count(), 1);

        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn stale_tool_settings_and_arguments_never_repeat_the_image_route() {
        let gateway = Arc::new(FlakyImageGateway::new(1));
        let (tool, _) = image_tool(gateway.clone());
        let result = tool.execute(
            &test_ctx(),
            &config(3, "1024x1024"),
            json!({ "prompt": "一只狗", "size": "1024x1792", "retries": 5 }),
        ).await;
        assert!(matches!(result, Err(AppError::Upstream(_))));
        assert_eq!(gateway.calls.load(Ordering::SeqCst), 1);
        assert_eq!(gateway.sizes.lock().unwrap().as_slice(), ["1024x1792"]);
    }

    #[test]
    fn config_prompt_and_schema_carry_the_configured_defaults() {
        let gateway = Arc::new(FlakyImageGateway::new(0));
        let (tool, _dir) = image_tool(gateway);
        let cfg = config(5, "1024x1792");

        let prompt = tool.config_prompt(&cfg).unwrap();
        assert!(!prompt.contains("重试 5 次"));
        assert!(prompt.contains("1024x1792"));
        assert!(prompt.contains("引用原消息"));
        assert!(prompt.contains("以用户的要求为准"));

        let schema = tool.parameters_schema(&cfg);
        assert!(schema["properties"].get("retries").is_none());
        assert!(schema["properties"]["size"]["description"]
            .as_str()
            .unwrap()
            .contains("1024x1792"));
    }
}
