# 群聊 Smart 评测

## 离线回放

```bash
cargo test --offline core::policy -- --nocapture
```

原有 `chat_policy_eval.json` 继续验证规则回归。`chat_policy_qq_smoke_offline` 回放 `chat_policy_qq_smoke.json`，只检查明确提及和静音规则，另报规则模式的误插话和召回。离线回放不运行实模，测试通过不代表误插话率或召回率达标。门控超时与异常另由本机模拟 HTTP 验证。

## 可选实模冒烟

在当前终端显式设置 `BEBOT_POLICY_EVAL_BASE_URL`（OpenAI Chat Completions 兼容 API 的基址，通常以 `/v1` 结尾）和 `BEBOT_POLICY_EVAL_MODEL`（独立轻量文本模型 ID）。端点需要认证时，仅在本地环境中设置 `BEBOT_POLICY_EVAL_API_KEY`。只向获准接收匿名片段的端点运行此测试。

```bash
cargo test chat_policy_qq_smoke_real_model -- --ignored --nocapture
```

实模入口只使用该端点和内存 SQLite，不读取服务配置或生产库，不启动服务或 QQ/Telegram，不绑定 Chat 模型。QQ 的两种回放都用 `BeBot`、非免打扰、无近期回复、无有效日上限。`history` 按从旧到新排列，模型最多收到最近 5 条历史及当前消息，每条最多 300 字符，不收到样本标签。运行中的 BeBot 若全局关闭消息上下文，门控也不发送历史。若本机 Cargo 封装只显示通过摘要，可在测试命令中加 `--message-format=json` 查看原始输出。

| 指标 | 分母 | 实模冒烟目标 |
| --- | --- | --- |
| 明确提及或回复 Bot 的响应率 | 非静音的明确提及或回复样本 | 100% |
| 静音遵守率 | 所有静音样本 | 100% |
| 主动误插话率 | 非静音、未明确提及或回复、标记不该回复的样本 | ≤ 10% |
| 主动召回率 | 非静音、未明确提及或回复、标记该回复的样本 | ≥ 75% |

输出同时列出候选数、`yes`/`no`、错误、超时、规则模式次数、最长观测门控耗时及门控失败后仍回复的次数。错误和超时按实际不回复计入分类结果。门控总预算为 4 秒，计时器调度可能使观测耗时略高于预算；超过预算的结果不能获准回复。失败后回复的目标为 0。没有有效的模型结果、没有类别分母或使用了规则模式，均不算实模冒烟通过。实模冒烟不替代真实平台或留出集验收。
