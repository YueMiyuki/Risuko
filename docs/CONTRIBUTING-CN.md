# Risuko 贡献指南

开始贡献之前，确保你已经理解了 [GitHub 的协作流程](https://guides.github.com/introduction/flow/)。

## 🌍 翻译指南

请先确定标准 BCP 47 语言标签 (**locale**)，如 `en-US` 或 `zh-CN`。支持的语言列表维护在 `crates/risuko-core/src/i18n.rs` 的 `AVAILABLE_LOCALES` 中。

翻译文件为共享 JSON 资源，按语言目录存放在 `src/shared/locales/<tag>/*.json`，其中 `src/shared/locales/en-US` 为参考语言。动态参数使用 `{{placeholder}}` 占位符，翻译时需保持与 `en-US` 相同的占位符名称。

每个语言目录下按功能模块划分 JSON 文件：

- about.json
- app.json
- cloudSinks.json
- edit.json
- health.json
- help.json
- menu.json
- preferences.json
- share.json
- stats.json
- subnav.json
- sync.json
- task.json
- window.json

菜单的国际化已经打散到了以上文件里。可以使用 `pnpm locale export <tag>` 导出缺失文案、用 `pnpm locale apply <tag> <file.json>` 合并译文，最后运行 `pnpm check:locales` 校验键名与占位符是否一致。
