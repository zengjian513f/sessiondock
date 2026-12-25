# 开发入门

先看[仓库规则](../AGENTS.md)与[架构](architecture.md)。术语查[词汇表](glossary.md)，
文件位置查[模块地图](module-map.md)。[文档索引](README.md)按操作和组件分组。

## 跟一次请求

1. 选操作。以[跨节点创建子会话](session-cli.md#父子关系)为例，先核对服务模式、目标节点、来源和父会话身份。
2. 从[路由表](route-ledger.md)找入口。经 [Hub](hub.md) 时，先看 Hub 如何选节点和转换身份，再看节点的处理函数。
3. 沿实现核对结果。SDK 创建看[回执](native-sdk.md#http-与事件)与[父级关系](metadata.md#创建时指定父会话)。
   交互式 CLI 创建看[启动回执](lifecycle-http.md)和[实例身份](terminal-identity.md)。
   把创建成功、输入投递、原生消费和轮次完成分开验证。
4. 对照[验证清单](validation.md)找覆盖这个操作的浏览器套件。记录证据时标明来源、节点或 Hub、合成或真实 CLI 及未覆盖范围。

## 在仓库根目录预览检查

```sh
python3 tests/run_validation.py --list
python3 tests/run_validation.py --only session_cli_browser --dry-run
python3 tests/check_docs_links.py
python3 tests/check_agents_md.py
```

前两条只列出计划。实际启动和验证按[开发手册](runbook-dev.md)使用合成数据、私有临时目录和回环监听。
