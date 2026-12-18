# dsh-pet-standalone（Tauri + Rust / Win32）

把 [dsh-pet](https://github.com/PC2005-cloud/dsh-pet) 插件里的桌宠重构为**单 exe 桌面宠物**，
桌宠主体继续使用 **Rust + Win32 原生 API**，并由 **Tauri 2** 承载设置页和任务气泡；程序直接解码
51 段 2560×1440、48 fps 的透明 WebM（VP9 + alpha），支持 OpenCode 和 DeepSeek Harness（DSH）Web 的本地事件流。

内置动画由原视频离线超分、补帧和去绿边制成。48 段使用[上游 720p 源片](https://github.com/PC2005-cloud/dsh-pet/releases/tag/assets-videos)，
「中秋赏月吃月饼」「小幅度原地 360 度旋转展示」「被落叶淹没」使用本项目原版 WebM，以保留原有动作。
播放器直接按视频时间码解码，运行时无需超分或补帧模型。

> **声明与致谢**：素材动画、动画链行为模型、交互设计均来自 [dsh-pet](https://github.com/PC2005-cloud/dsh-pet) 与
> [dsh-pet-indesktop](https://github.com/MerZlin/dsh-pet-indesktop)（原 Python 版），特此声明并致谢。

透明桌宠和动画渲染仍由 Win32（`CreateWindowExW` / `UpdateLayeredWindow`）完成；Tauri/WebView2
仅用于结构化设置窗口和桌宠上方的消息/问题气泡。动画素材全部嵌入可执行文件。

## 特性

- **多角色**：内置 shenshen 形象 + 支持外部扩展角色目录（exe 同目录或 `%APPDATA%/dsh-pet-standalone/characters/` 放 `<角色id>/videos/*.webm` 即可），右键/托盘菜单可随时切换角色
- **动态动画分类**：按 `videos/` 子目录（`idle/turn/move/click/drag/random`）、`manifest.json`、文件名关键词自动分类；待机/转向支持多视频二级菜单
- **多桌宠**：右键菜单「生成新桌宠」可创建多只，每只独立动画链/位置/朝向/大小/置顶；「删除此桌宠」移除当前，配置 `pets` 数组自动持久化，启动时全部恢复
- **DSH 实时事件（当前浏览器协议）**：接入 DSH Web 的 `/api/remote.mux` WebSocket，订阅 `$events` 转发流（会话增删、运行状态、Agent 错误、待答问题/审批瀑布）与 `session/control` 控制流（后台任务、投影），会话列表走 `POST /api/session/list`，自动重连
- **DSH Web 认证**使用 `dsh web` 输出的网址或令牌登录。连接时换取会话 Cookie。如果重启服务后提示令牌失效，在设置里更新登录链接。
- **OpenCode 配对**使用本机 [OpenCode 官方配对流程](https://opencode.ai/docs/cli/web) 和 [2.5.1 API](https://github.com/anomalyco/opencode/blob/v2.5.1/packages/protocol/openapi.json)。桌宠通过 HTTP 读取会话和提交答复，通过 SSE 监听事件，无需读取 SQLite 数据库。
- **并行监听**默认让一只桌宠同时监听 OpenCode 和 DSH Web 的所有会话，新建会话自动加入。右键「监听范围」可选择全部、仅 OpenCode 或仅 DSH Web。旧版明确指定的会话绑定会保留。
- **任务气泡**标明服务、会话短编号和标题。提问和审批优先展示，点击「下一条」可切换待办并保留填写中的回答。在其他客户端已处理的请求会自动收起。普通通知最多排队 12 条，同一回合结束会合并未展示的开工通知。
- **事件动画映射**：任务开始/结束、问题、审批、错误和后台任务可在设置中选择当前角色的任意动画；高频 token/工具事件默认忽略
- **随机动作时间**：可配置随机动作的最短与最长触发间隔
- **动画链**：随机动作按配置时间窗触发，间隙自动循环待机 / 转向 / 移动，永不停止
- **高分屏适配**：根据窗口所在显示器 DPI 动态计算物理尺寸，跨屏拖动时自动刷新
- **透明窗口**：`UpdateLayeredWindow` 逐像素 alpha 合成，半透明边缘保留
- **缩小抗锯齿**按屏幕像素覆盖的面积对预乘颜色和透明度一起采样。缩放比例或显示器 DPI 改变时自动更新采样权重，点击检测沿用缩放后的透明度。
- **细节增强**在缩小后提高线条的局部明暗对比，限制亮边并保持透明度不变。强度随实际渲染尺寸调整，原始尺寸下自动关闭。
- **鼠标穿透**：`WM_NCHITTEST` 按像素 alpha（<128 穿透），等效原版命中层
- **点击回应**：待机时点击随机播 3 种回应动画
- **拖拽**：`SetCapture` 捕获鼠标 + 全局坐标跟手，快速拖拽不丢事件
- **右键菜单**包含设置、播放任意动画、切换角色、回到右下角、置顶、不移动、开机自启、大小、生成新桌宠和删除此桌宠。
- **大小**可选 50%、72%、85%、100%、125%、150%、175% 和 200%。新桌宠默认 85%，已有桌宠启动时恢复上次保存的大小。
- **系统托盘**：设置、显示/隐藏全部、切换角色、生成新桌宠、开机自启、退出
- **开机自启**：HKCU\...\Run 注册表键（无需管理员）
- **VP9 alpha 解码**：静态链接 libvpx，主色 + BlockAdditional alpha 双路解码合成 RGBA

## 快速开始

```sh
# 素材（assets/videos/，51 个 webm）已包含在本仓库，无需手动获取。

# 首次构建需先编译 libvpx 静态库（见下），之后：
cargo build --release

# 运行（默认连接 127.0.0.1:3080）
target/release/dsh-pet.exe

# 首次使用：DSH Web 默认开启令牌认证。先运行 `dsh web`，把输出的
# http://127.0.0.1:3080/?token=… 整行（或其中 token 参数）粘贴进
# 桌宠设置 → 「认证令牌（token）」并保存；之后桌宠自动换取并
# 复用会话 Cookie。若令牌已失效请更新。

# 启动时直接打开设置窗口
target/release/dsh-pet.exe --settings

# 验证指定会话确实出现在 DSH 会话列表且事件流就绪（令牌读自已保存配置）
target/release/dsh-pet.exe --dsh-probe 127.0.0.1:3080 <session-id>
```

## 连接 OpenCode

1. 启动本机 OpenCode，右键桌宠进入「设置」，在 OpenCode 区域点击「自动配对」。桌宠优先调用 OpenCode Desktop 自带的 CLI（`%APPDATA%\ai.opencode.desktop\cli\<版本>\opencode-cli.exe`，并兼容旧的 `%LOCALAPPDATA%\Programs\@opencode-aidesktop` 和 PATH 上的 CLI），执行 `opencode pair`。也可以选「使用配对链接」，粘贴该命令生成的未使用本机链接。
2. 状态显示「监听中」后无需选择会话。需要固定到某一会话时，在设置的「监听范围」展开「查找指定会话」，按标题、工作目录或编号搜索并保存，每次最多展示 6 条结果。只用 OpenCode 时可以关闭 DSH Web 监听。DSH 只支持 `dsh web` 启动模式。
3. 气泡支持单选、多选、文本、布尔值和数字，以及按前面答案显示的条件问题。含隐藏字段或外部确认步骤的表单会提示回到 OpenCode 处理。

配对立即生效，OpenCode 令牌保存在当前用户的 Windows 凭据管理器中。下次启动会自动连接。「断开并忘记」会停止桌宠监听并删除本机保存的配对凭据。

命令行也可用 `dsh-pet.exe --opencode-pair` 配对，或用 `dsh-pet.exe --opencode-probe` 验证已保存的凭据、会话列表和事件流。发布版可在 PowerShell 中检查退出码，0 表示通过。

```powershell
(Start-Process .\target\release\dsh-pet.exe -ArgumentList '--opencode-probe' -Wait -PassThru).ExitCode
```

## 构建 libvpx 静态库（首次）

需要：Visual Studio 2026（MSVC）、nasm、MSYS2 make（`tools_msys/`）。

```bat
git clone --depth 1 --branch v1.14.1 https://github.com/webmproject/libvpx vendor_libvpx
build_libvpx.cmd   rem configure（禁用 vp8/encoder，仅 VP9 解码器）
```

产物：`vendor_libvpx/x64/Release/vpxmd.lib`（~7.6MB，链接后 dead-code 消除）。

## 构建 Tauri（设置 / 气泡 / 安装包）

本程序本体是 **Tauri 2** 应用：设置页与任务气泡由 WebView2 承载，透明桌宠仍使用原生
Win32 窗口渲染。`tauri.conf.json` 的 `frontendDist` 直接指向 `ui/`，其中是静态
HTML/CSS/JavaScript，因此不需要安装 Node.js，也没有单独的前端构建步骤。

构建前需要确认：

- 已安装 Rust stable 的 MSVC 工具链，以及 Visual Studio 的“使用 C++ 的桌面开发”组件
- 已按上一节生成 `vendor_libvpx/x64/Release/vpxmd.lib`
- 开发和直接运行 exe 时，系统已安装 Microsoft Edge WebView2 Runtime

### 构建可直接运行的 exe

```sh
cargo build --release --bin dsh-pet
target/release/dsh-pet.exe
```

该命令会把 `ui/` 和动画素材一起嵌入 `dsh-pet.exe`，但不会生成安装包。启动时需要直接
打开设置页时，可以执行：

```sh
target/release/dsh-pet.exe --settings
```

### 开发调试

首次使用先安装与项目匹配的 Tauri 2 CLI：

```sh
cargo install tauri-cli --version "^2.0.0" --locked
cargo tauri dev
```

本项目没有独立前端开发服务器。Tauri CLI 会根据 `frontendDist` 为 `ui/` 启动内置开发
服务器，并在静态页面发生变化时进行简单热刷新。

### 构建 NSIS 安装包

```sh
cargo install tauri-cli --version "^2.0.0" --locked
cargo tauri build
```

`tauri.conf.json` 已将打包目标限定为 NSIS，64 位 Windows 的默认产物为：

```text
target/release/bundle/nsis/dsh-pet_<version>_x64-setup.exe
```

安装包使用 `downloadBootstrapper` 模式：目标电脑缺少 WebView2 时会静默下载安装，因此该
场景需要能够访问网络。直接关闭设置窗口不会退出桌宠，请使用桌宠右键菜单或系统托盘中的
“退出”。修改 `ui/` 后，开发模式会刷新页面；Release exe 和安装包则需要重新构建。

## 目录结构

```
├── src/
│   ├── main.rs         # 入口 + 托盘图标生成
│   ├── win32.rs        # 纯 Win32 窗口（透明 + 穿透 + 渲染 + 消息循环）
│   ├── resample.rs     # 面积采样、镜像、细节增强和透明度命中检测数据
│   ├── app.rs          # 应用逻辑（多宠物 + 角色切换 + 菜单分发）
│   ├── pet.rs          # 单只桌宠（状态机 + 交互 + 菜单快照）
│   ├── menu.rs         # 异步原生弹出菜单（不阻塞主线程动画）
│   ├── role.rs         # 多角色目录 + 素材加载（内置/外部）
│   ├── dsh.rs          # DSH HTTP / WebSocket 协议与事件归一化
│   ├── opencode/       # OpenCode 官方配对、会话、事件和答复
│   ├── runtime.rs      # 网络/Tauri/Win32 UI 线程消息桥
│   ├── settings.rs     # Tauri 设置窗口与 IPC
│   ├── bubble.rs       # 桌宠上方任务/提问气泡
│   ├── state.rs        # 动画常量 + 动态分类 + 动画链
│   ├── clip.rs         # 解码管线（VP9 主色 + alpha → BGRA 合成）
│   ├── webm.rs         # WebM/EBML 解析（BlockAdditions alpha）
│   ├── vpx.rs          # libvpx FFI 绑定（静态链接 vpxmd.lib）
│   ├── config.rs       # 配置持久化（%APPDATA%/dsh-pet-standalone）
│   ├── autostart.rs    # 注册表开机自启
│   ├── tray.rs         # 系统托盘（Shell_NotifyIconW）
│   └── monitor.rs      # 屏幕工作区
├── build.rs            # 素材打包（51 webm → assets.pak + 索引）
├── ui/                 # 设置页与气泡页（Tauri WebView）
├── capabilities/       # Tauri 窗口权限
├── tauri.conf.json     # Tauri 应用/打包配置
├── tools/              # 验证/诊断脚本
├── tools_msys/         # MSYS2 make（libvpx 构建）
├── vendor_libvpx/      # libvpx 源码 + vpxmd.lib
└── build_libvpx.cmd    # libvpx 构建脚本
```

## 外部角色扩展

在 exe 同目录或 `%APPDATA%/dsh-pet-standalone/` 下建 `characters/<角色id>/videos/`，
放入该角色的 webm 动画（`videos/` 下可按 `idle/turn/move/click/drag/random` 子目录分类），
重启或右键「切换角色」即可使用。也可在角色目录放 `manifest.json` 精确指定分类：

```json
{ "idle": "待机.webm", "turn": "转身.webm", "moves": ["走路.webm"], "clicks": ["点头.webm"], "drag": "拖拽.webm" }
```

## 素材解码管线

```
webm 文件 → EBML 解析（Segment/Tracks/Cluster）
  ├─ Block (0xA1)        → VP9 主色帧 → libvpx 解码 → YUV420
  └─ BlockAdditions      → alpha VP9 灰度帧 → libvpx 解码 → alpha 平面
      (0x75A1 > BlockMore 0xA6 > BlockAdditional 0xA5)
                        → 合成 BGRA premultiplied（BT.601 limited）
                        → 面积采样 + 镜像 → 亮度细节增强 → UpdateLayeredWindow
```

## 验证

- `cargo test --all-targets`：配置迁移、DSH 地址校验与事件映射等回归测试
- `python tools/menu_animation_check.py [exe路径]`：右键打开宠物菜单期间动画继续播放，菜单项命令正常回传执行
- `cargo test --locked --bin dsh-pet live_opencode_roundtrip -- --ignored --nocapture` 使用已配对的真实 OpenCode 服务，在临时会话中校验表单答案和审批回执，结束时删除该会话。测试不调用模型或执行工具。
- `cargo run --bin role_test`：验证内置角色加载与动态动画分类
- `dsh-pet --dsh-probe ...`：连接真实 DSH mux 并确认目标会话的 `session/subscribed`
- `cargo run --bin decode_check`：解析 51 个动画（12291 帧）、alpha 分布校验、解码性能（<40ms/帧）
- `tools/win_diag.py`：窗口诊断（位置/尺寸/可见性）

配置保存在 `%APPDATA%/dsh-pet-standalone/config.json`。v1/v2/v3 的宠物位置、旧 DSH 事件映射与默认角色会在读取时兼容迁移。
