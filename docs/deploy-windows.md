# Windows 节点原生构建与滚动部署

这是 Windows OpenSSH 的构建和更新流程。不要记录生产地址或凭据。
`SD_SOURCE`、`SD_RUNTIME`、`SD_BACKUP` 必须是已核对的绝对路径。

## 1. OpenSSH 下直接使用真实 Rust 工具链

Windows SSH 可能拒绝 rustup shim，并返回 OS error 448。因此直接调用稳定
MSVC 工具链中的 `cargo.exe`，并把 `RUSTC`、`RUSTDOC` 都指向该工具链；
默认部署使用 `cargo check --all-targets` 做编译检查（仓库不含单元测试）。

```bat
set "SD_TOOLCHAIN=%USERPROFILE%\.rustup\toolchains\stable-x86_64-pc-windows-msvc"
set "RUSTC=%SD_TOOLCHAIN%\bin\rustc.exe"
set "RUSTDOC=%SD_TOOLCHAIN%\bin\rustdoc.exe"
"%SD_TOOLCHAIN%\bin\cargo.exe" --version
"%RUSTC%" --version
"%RUSTDOC%" --version
```

文件缺失或版本检查失败时停止。`rustup which` 仅用于诊断。

## 2. 在独立目录中构建选定源码

统一用 [部署工具](deployment.md) 生成源码快照：默认 HEAD，仅加入 `--allow-dirty PATH`
明确点名的未提交文件；其他会话的改动不进入产物。Windows 从同一快照原生构建，
静态文件也取自该快照。不要在生产运行目录中执行 Cargo。

```bat
set "SD_SOURCE=<independent-build-directory>"
cd /d "%SD_SOURCE%"
set "SD_TOOLCHAIN=%USERPROFILE%\.rustup\toolchains\stable-x86_64-pc-windows-msvc"
set "RUSTC=%SD_TOOLCHAIN%\bin\rustc.exe"
set "RUSTDOC=%SD_TOOLCHAIN%\bin\rustdoc.exe"

"%SD_TOOLCHAIN%\bin\cargo.exe" check -p sessiondock --all-targets --locked
"%SD_TOOLCHAIN%\bin\cargo.exe" build -p sessiondock --release --locked
```

编译检查和 release 构建都成功后，记录发布日期版本号再部署。错误 448 属于工具链问题；
修正后重建，不得复用旧 EXE。

## 3. 暂存、备份与换入

统一部署工具负责暂存新 EXE 和版本标记、备份、停止 Web 服务、换入产物、重启与失败
回滚，具体顺序见第 5 节。不手工复制生产产物或另行重启，不停止现有 `ptyhost.exe` 或 `sdkhost.exe`。
首次安装或修改 SDK 宿主时加 `--with-sdkhost`，原生编译、暂存、备份和回滚均包含
`sdkhost.exe`；普通服务发布先检查宿主已安装，web-only 不补装或替换宿主。
纯前端使用 `--web-only`，目标覆盖所有提供受影响组件的已启用实例，见
[部署合同](deployment.md)。

## 4. 部署后验收

每次更新检查：

1. Web 服务由既有监督器管理并处于健康状态；配置检查和 `/api/health` 成功。
2. 线上 `sessiondock.exe.version` 等于本次发布日期版本号。
3. host 记录数和既有 `ptyhost.exe` 的 PID、创建时间、Session ID 不变。
4. 生产只用只读健康检查；行为验证在私有临时目录运行 Chromium 合成套件。
5. 记录回滚目录、版本号、健康结果和平台限制；新工作写入 `TODO.md`。

静态文件和 EXE 必须来自同一份选定源码快照，不混入工作区后续改动。

## 5. 用 deploy.py 部署

`deploy/sdtargets/windows.py`（kind `windows-node`）把第 1–4 节和 `restart-session1.cmd` 的
操作手法固化为 [deploy/deploy.py](deployment.md) 的一个目标。`deploy/targets.local.json`（不跟踪）
里的条目形状见 `deploy/targets.example.json`：`ssh`/`ssh_port`、`prefix=<SD_RUNTIME>`、
`service.restart_cmd`（节点上的 `restart-session1.cmd`）、`build_on_target: true`、
`extra.source_dir=<SD_SOURCE>`（必须在 `<SD_RUNTIME>` 之外）、`extra.toolchain_bin`
（`%SD_TOOLCHAIN%\bin`）。可选 `service.python` / `service.shortcut`；缺省时 probe 从
`restart_cmd` 的 `set PY=` / `set LNK=` 行读取。

```sh
python3 deploy/deploy.py build
python3 deploy/deploy.py push --stage <stage> --targets <name> --dry-run   # 只 probe，并把要上传的三份 .cmd 全文打印出来
python3 deploy/deploy.py push --stage <stage> --targets <name>
python3 deploy/deploy.py rollback --targets <name> --backup <SD_RUNTIME>\backup-deploy-<short>-<UTC stamp>
```

与 Linux/macOS 的差别：

- 经 SSH 到达的命令由 cmd.exe 执行，且单行 `a & echo %ERRORLEVEL%` 里的 ERRORLEVEL 在解析时就已展开，
  拿不到真实退出码；所以多步操作都以 ASCII `.cmd` 文件（模板在 `deploy/windows/`，批处理文件里
  出现非 ASCII 字节会让 `cd /d` 失效）上传到 `<SD_SOURCE>\.deploy\` 后执行。没有 rsync，上传用 scp。
- stage：提交的 zip（由 `source.tar` 在构建机上转换）上传后 `Expand-Archive -Force` 到 `<SD_SOURCE>`
  （保留 `target\`），`build.cmd` 用工具链目录里**真实的** `cargo.exe` 并把 `RUSTC`/`RUSTDOC` 指向同一
  工具链（`.cargo\bin` 下的 rustup shim 是 reparse point，提权的 SSH 进程执行会报 448）；stage 的测试
  模式（`deploy.py --test`，见 [deployment.md](deployment.md#测试门build--test--push)）不是 `none` 时
  `build.cmd` 渲染 `TEST=1`，在解压之后、构建之前对选定软件包运行 `cargo.exe check <selected packages> --all-targets --locked`
  （`TEST_FAILED` → 退出码 18，该目标 `FAILED`，什么都没暂存；日志 `<SD_SOURCE>\.deploy-test.log`），
  处理器还要求输出里有 `TEST_OK`；除退出码外
  构建前仅清除源码目录 `target\release` 下本次选择的可执行文件，构建后逐个确认已生成。未选择的暂存文件不参与替换。产物
  `copy /y` 成 `bin\sessiondock.new.exe`，附带 `sessiondock.new.exe.version` 日期版本标记；web 快照 zip
  解到 `web.staging\`。
- backup：`backup.cmd` 拷 `bin\*.exe`、`robocopy /MIR` 整个 `web\`（robocopy 退出码 < 8 为成功）。
- swap + restart 是**同一份** `swap-restart.cmd`，逐行镜像 `restart-session1.cmd`：
  `process_identity.py --include-supervisor` 停旧进程 → `move /y bin\sessiondock.new.exe
  bin\sessiondock.exe`（运行中的 exe 被锁，必须停后再换；旧文件先改名停放，ptyhost.exe 宿主不受影响）
  → `robocopy /MIR web.staging web` → 清 STOP/lock → PowerShell ScheduledTasks 模块创建并启动仅交互登录时可运行的一次性任务
  `explorer.exe SessionDock.lnk` 在桌面会话里拉起（会话号随登录变化，不固定是 1；只有 session 0 不合格）→ 打印 pid/session/父进程与 `term/list` 状态码。
  因此重启发生在 swap 里，`restart()` 之后是空操作；rollback 把备份拷回 `.new.exe` / `web.staging` 后
  再跑同一份脚本。绝不从 SSH 直接 `start_sessiondock.py start`（会造出 session 0 的 supervisor）。
- verify：`/api/meta` 在健康超时内应答且 `sessiondock.exe` 的 pid 已变、`Win32_Process` 里它的
  SessionId 不为 0（桌面会话）、二进制版本标记等于 stage 日期版本、发布 web 时 `build` 等于该日期版本、probe 时的每个
  `ptyhost.exe` pid 仍在、host 记录数不少于之前；`etc\deployed-commit` 由 PowerShell `Set-Content` 写入。

自动化的离线计划不构成 Windows 实机验收。涉及此路径的变更先用 `--dry-run`
核对命令，再按本节 verify 核对桌面 SessionId、进程、版本、健康和既有 ptyhost。
受管终端路径与发布自动化是不同验证范围，不能互相代替。
