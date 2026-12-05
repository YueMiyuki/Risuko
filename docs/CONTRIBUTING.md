# Risuko Contributing Guide

Before you start contributing, make sure you already understand [GitHub flow](https://guides.github.com/introduction/flow/).

## 🌍 Translation Guide

First you need to determine the BCP 47 language tag as **locale**, such as `en-US` or `zh-CN`. Existing locales are listed in `AVAILABLE_LOCALES` in `crates/risuko-core/src/i18n.rs`.

The locale files are shared JSON assets organized by language under `src/shared/locales/<tag>/*.json`, with `src/shared/locales/en-US` as the reference locale. Dynamic values use `{{placeholder}}` syntax and must preserve the exact placeholder names from `en-US`.

Each locale directory contains JSON files split by feature area:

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

Menu translations live in these same files. You can export missing strings and merge translations back with `pnpm locale export <tag>` and `pnpm locale apply <tag> <file.json>`, then verify placeholder and key parity with `pnpm check:locales`.
