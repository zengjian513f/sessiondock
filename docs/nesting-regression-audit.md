# 附属关系核验范围

现行附属关系只有 `nest_parent`；原生 subagent 归属仍由原生历史提供。
自动初始化不覆盖用户显式挂载/解除决定，整组操作保留依赖闭包与阻碍项。
当前数据合同见[元数据](metadata.md)，范围与原生文件见[克隆](session-clone.md)、
[移动](session-move.md)。下表是相关浏览器路径索引，不是某次执行通过记录。

| 范围 | 对应实现与浏览器路径 |
| --- | --- |
| 本机 SDK 创建按 HTTP 调用者进程初始化附属 | `sdk_spawn_browser.py` 验证创建、回执、列表、重试、解除与普通浏览器新建 |
| SSH 调用者新建 SDK 会话 | `sdk_ssh_spawn_browser.py` 的兼容采集和 resource-agent 两种模式验证请求期间和请求结束后到达的跨机证据、同 SID 隔离、Hub 树形、重试，以及等待期间的显式解除 |
| 本地 exec / headless CLI 按进程证据自动附属 | `codex_exec_nest_browser.py` 验证 detached dispatcher、后台发现、扫描、退出和重启 |
| 外部 Codex SDK 在子进程退出后提交启动回执 | `codex_exec_nest_browser.py` 验证调用者身份、失败任务、分发器退出及服务重启后到达的原生历史、解除后重试 |
| OpenCode 按启动者证据初始化附属 | `opencode_spawn_browser.py` 验证两类发起方、歧义目录、原生子代理和恢复旧会话 |
| SSH 远程 CLI 按跨节点证据初始化附属 | resource-agent 与兼容采集路径都参与，只初始化尚未决定的父关系；`process_links_browser.py` 两种模式验证跨节点、同 SID 隔离、解除后重采样与重启 |
| 整组操作保留缺失或远程父会话阻碍项 | 以 `nest_parent` 双向计算闭包，保留阻碍项；`session_mixed_clone_browser.py` 从按钮发起两种失败计划 |
| 部分移动清理核对新增附属会话 | 检查组外 `nest_parent` 引用，使用被捕获的身份，即使父文件已经进入回收站；`session_bundle_browser.py --peer <SSH 别名> --move --preserve` 在三种来源的部分清理后新增附属会话，再从页面重试 |
| 旧推断父关系按原生时间校验 | 旧推断迁移为待校验的单一父关系，采样时排除比孩子更晚的父；`spawn_chronology_browser.py` 保留真实错误夹具，验证修复、星标和显式用户挂载 |
| 同一对话的续写不初始化为附属 | 初始化时排除 `continued_in` 后继，修复旧推断；`nest_tree_browser.py` 验证续写、隐藏父级、历史读取与树形展示 |
| 导入保留显式解除附属决定 | 转换器携带私有初始化决定；`codex_exec_nest_browser.py` 实际运行转换器，再启动拥有进程证据的服务并点击导入会话，验证扫描和重启不重新挂载 |
| 复制与移动保留显式解除附属决定 | 同机重写、跨机导入及接收端合并携带私有初始化决定；`session_mixed_clone_browser.py` 与 `session_mixed_bundle_browser.py --peer <SSH 别名>` 验证十四会话混合组、两种身份模式、源数据及目标关系 |
| 前缀导入核对目标已有父关系冲突 | 检查目标父关系冲突；`session_prefix_browser.py --peer <SSH 别名>` 用真实页面确认，验证三种来源都保留目标父关系和原历史 |

`nest_initialized` 是私有决定标记，不是第二套父关系，API 不返回它。
显式挂载/解除以及已初始化关系为 true；旧推断待原生时间/续写校验时为 false。
缺省不补造用户决定，已丢失的历史操作不按目录或时间猜回。
验证必须保留自动附属、错误时间及用户决定断言，不以放宽预期替代修复。
