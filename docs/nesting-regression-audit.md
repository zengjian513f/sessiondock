# 附属关系核验范围

现行附属关系只有 `nest_parent`；原生 subagent 归属仍由原生历史提供。
自动初始化不覆盖用户显式挂载或解除决定。[移动所选会话](session-move.md)保留物理依赖，
显示关系可跨机器。见[元数据](metadata.md)和[事务恢复](session-clone.md)。下表是相关浏览器路径索引，不是某次执行通过记录。

| 范围 | 对应实现与浏览器路径 |
| --- | --- |
| 本机 SDK 创建按 HTTP 调用者进程初始化附属 | `sdk_spawn_browser.py` 验证创建、回执、列表、重试、解除与普通浏览器新建 |
| SSH 调用者新建 SDK 会话 | `sdk_ssh_spawn_browser.py` 的兼容采集和 resource-agent 两种模式验证请求期间和请求结束后到达的跨机证据、同 SID 隔离、Hub 树形、重试，以及等待期间的显式解除 |
| 本地 exec / headless CLI 按进程证据自动附属 | `codex_exec_nest_browser.py` 验证 detached dispatcher、后台发现、扫描、退出和重启 |
| 外部 Codex SDK 在子进程退出后提交启动回执 | `codex_exec_nest_browser.py` 验证调用者身份、失败任务、分发器退出及服务重启后到达的原生历史、解除后重试 |
| OpenCode 按启动者证据初始化附属 | `opencode_spawn_browser.py` 验证两类发起方、歧义目录、原生子代理和恢复旧会话 |
| SSH 远程 CLI 按跨节点证据初始化附属 | resource-agent 与兼容采集路径都参与，只初始化尚未决定的父关系；`process_links_browser.py` 两种模式验证跨节点、同 SID 隔离、解除后重采样与重启 |
| 跨机移动与远程父级 | [选择迁移](../tests/session_selected_move_browser.py) 核对可选成员、跨机附属和原生依赖。远程父级用于展示关系，不能据此阻止独立成员迁移 |
| 旧推断父关系按原生时间校验 | 旧推断迁移为待校验的单一父关系，采样时排除比孩子更晚的父；`spawn_chronology_browser.py` 保留真实错误夹具，验证修复、星标和显式用户挂载 |
| 同一对话的续写不初始化为附属 | 初始化时排除 `continued_in` 后继，修复旧推断；`nest_tree_browser.py` 验证续写、隐藏父级、历史读取与树形展示 |
| 导入保留显式解除附属决定 | 转换器携带私有初始化决定；`codex_exec_nest_browser.py` 实际运行转换器，再启动拥有进程证据的服务并点击导入会话，验证扫描和重启不重新挂载 |
| 前缀导入核对目标已有父关系冲突 | 检查目标父关系冲突；[前缀迁移](../tests/session_prefix_browser.py) 的 `--peer` 用例 用真实页面确认，验证三种来源都保留目标父关系和原历史 |

`nest_initialized` 是私有决定标记，不是第二套父关系，API 不返回它。
显式挂载/解除以及已初始化关系为 true；旧推断待原生时间/续写校验时为 false。
缺省不补造用户决定，已丢失的历史操作不按目录或时间猜回。
验证必须保留自动附属、错误时间及用户决定断言，不以放宽预期替代修复。
