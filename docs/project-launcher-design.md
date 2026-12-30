# 项目启动器集成设计方案

状态：待确认，尚未编码。调研基于 Zed `a83ce67`、GPUI `ae35287` 和启动器 `e7a3d0e`。

文中结论来自阅读源码；写明「实测」的内容已运行验证，标注「待验证」的内容需要第 0 期实测。

## 1. 结论

1. **采用方式 A，用 GPUI 自带的 `NativeView` 嵌入网页。** 当前锁定的 GPUI 版本已经支持把 `NSView` 合成到 GPUI 内容下方，弹窗遮挡、坐标换算、分屏裁剪和焦点切换都由它处理，不需要自己挂 `NSView` 或监听 `ModalLayer`。
2. **启动器现在是 WKWebView + CEF 混合架构。** 列表、调试面板和详情弹层是 WKWebView，被预览的业务页面在 CEF 里运行。
3. **先只用 WKWebView，CEF 放到最后单独决定。** 业务页面放进独立的顶层 WKWebView，并实现与现有 CEF 相同的桥接协议，这样预览前端和追踪脚本基本不用改。字段追踪链路已在 WKWebView 中实测可用（见 3.4）。
4. **`src/host` 继续用 Node 运行，协议和运行目录不变。** 已启动的服务能被两边同时识别。
5. **原生桥接用 Rust 重写，不链接现有 Swift。** 现有代码靠 `NSWindow` 区分预览，而 Zed 的多个 Tab 共用一个窗口，这套识别方式不能沿用。

## 2. 启动器现状

### 2.1 浏览器内核

| 部分 | 内核 | 依据 |
|---|---|---|
| 项目列表 `popup.html` | WKWebView | `main.swift:659` |
| 预览外壳 `phone.html` / `pc.html` | WKWebView | `main.swift:1439` |
| 响应详情 `detail.html` | WKWebView | `main.swift:1380` |
| 被预览的业务页面 | CEF 158，作为外壳 WKWebView 的子视图 | `main.swift:226`、`Chromium.mm:205` |

`main.swift:1299` 把 `cef` 固定为 `true`。前端在它为假时改用 iframe（`phone.js` 的 `show()`），并走 `inspector` 消息通道。这条分支目前没有入口使用，集成时也不采用：它依赖跨站 iframe，存储受 WebKit 限制。

### 2.2 JS 与原生的桥接

页面通过 `window.webkit.messageHandlers.<名称>.postMessage()` 调用，并等待返回值。

| 通道 | 用途 |
|---|---|
| `native` | 主通道，见下表 |
| `inspector` | iframe 模式下的元素悬停、选中和右键目标 |
| `location` / `locationCache` | 系统定位、后台定位缓存 |
| `storagePersist` | 保存预览页的 localStorage |
| `clipboardFiles` | 读取剪贴板里的文件和图片 |

`native` 的 action：

| 处理方 | action |
|---|---|
| 转给 Node host | `list` `start` `wait` `stop` `terminal` `app` `scan` `clean` `log` `page-titles` `weixin-qrcode` `weixin-preview-start` `log-source` `resolve-source` `api-source` |
| 原生处理 | `open-source` `openURL` `openInBrowser` `swagger-fields` `inspect-dom` `detail-update` `detail-event` `sync-route` `sync-refresh` `sync-debug-height` `copy-diagnostic-text` `request-baseline` `restart-app` |
| 仅 CEF | `cef-layout` `cef-navigate` `cef-command` `cef-throttle` |

host 还支持 `save` 和 `delete`，但原生层的白名单没有放行，集成时保持不放行。

### 2.3 Node host

- 每个请求启动一次 `host.cjs`，通过 stdio 收发一条消息：4 字节小端长度 + JSON，上限 1 MiB。
- 服务由独立的 `worker.cjs` 进程持有，关闭启动器不影响服务。
- 判断服务是否由自己启动，依据是 PID 文件，以及进程命令行是否包含 `worker-paths.json` 里登记的 worker 路径。

集成前需要解决的硬编码：

| 位置 | 内容 |
|---|---|
| `host.cjs:1` | Node 的绝对路径 |
| `host.cjs:5`、`worker.cjs:4` | 配置文件的相对路径 |
| `host.cjs:53-64` | 业务项目的进程特征 |
| `main.swift` 多处、`phone.js`、`build-web.sh` | 端口白名单和品牌标识 |
| `main.swift:534` | 接口文档服务地址 |

## 3. 渲染方案

### 3.1 `NativeView` 已经解决的问题

`gpui::NativeView::new(view, window, cx)` 返回可以直接放进元素树的句柄。

| 交接文档中的难点 | GPUI 的处理 |
|---|---|
| 命令面板、菜单被网页遮挡 | 网页合成在 GPUI 内容**下方**，后绘制的元素自然盖住它 |
| 坐标系与 Retina 缩放 | 每帧按元素边界换算并设置 frame |
| 分屏和裁剪 | 用外层容器按 content mask 裁剪 |
| 切换 Tab | 不绘制时自动隐藏，页面状态保留 |
| 鼠标穿透 | 按 GPUI 命中测试决定事件归属 |
| 键盘焦点 | first responder 跟随 `FocusHandle` |

因此方式 B 的主要理由（避开遮挡）不再成立，也不需要截图占位。列表是否改为 GPUI 原生，只是以后的视觉选择。

### 3.2 仍有的限制

- 视图绑定在创建它的窗口。Tab 移到另一个 Zed 窗口时必须重建网页，页面状态会丢失，只能恢复路由。
- 视图按不透明处理，不受元素透明度影响。
- 移动或缩放时，网页可能比 GPUI 慢一两帧；用 `set_background` 设置接近的底色来掩盖。
- 只支持 macOS。其他平台不注册入口，保证仍能编译。
- `NativeView` 是较新的接口，同步上游时可能变化，所以只允许 `web_view.rs` 接触它。

### 3.3 为什么暂不内嵌 CEF

| 问题 | 影响 |
|---|---|
| CEF 要求 `NSApplication` 实现 `CefAppProtocol` | GPUI 的 `GPUIApplication` 没有实现，需要在运行时补方法，或修改外部依赖 GPUI |
| 消息循环要由 Zed 主线程驱动 | 现有实现有可见页面时每秒调用 60 次，可能影响编辑器流畅度 |
| 主进程崩溃域共享 | CEF 浏览器进程出错会带走整个 Zed |
| 打包 | 需要 framework 和 5 个 Helper；现有启动器 App 为 346 MB |
| 签名 | Zed 的 `disable-library-validation` 目前是注释状态，正式签名时要重新评估 |
| 内存 | 本机 8 GB。独立版实测约 2.2 GB，但其中约 1.5 GB 来自未释放的旧预览页（见下文），不能全算作 CEF 的开销 |
| 与独立版共存 | 缓存目录和 9223 调试端口都会冲突 |

独立版的内存泄漏原因：`main.swift` 的 `destroyPreview` 先从 `previews` 移除窗口，再调用 `debugViews(in:)`。双品牌预览靠 `previews["dual-phone"]` 识别，此时已识别不到，返回空列表，两个 CEF 页面因此不会关闭。集成时每个会话必须自己持有并释放页面，不能靠反查窗口。

WKWebView 模式与独立版的已知差异：

- 没有网络限速；可以在脚本里模拟接口延迟，但覆盖不到图片等静态资源。
- 渲染引擎是 Safari 内核，与 Chrome 有差异。
- 没有 9223 远程调试端口。人工调试可改用 Safari 网页检查器，但依赖该端口的外部工具（例如读取预览页的 MCP）会失效，需要另做接口。
- 控制台日志的源码定位会偏一层，需要修改 `debug-hook.js`（见 3.4）。
- 没有 `Touch` / `TouchEvent` 构造函数，触摸模拟走脚本里已有的兼容分支；手势效果待验证。
- 网页存储不与独立版共用，首次需要重新登录。
- 预览是 Zed 的 Tab，不能悬浮在其他应用上方，也不能从其他应用里直接呼出。

如果必须与独立版完全一致，就要把 CEF 验证提前到第 0 期。

### 3.4 调试与追踪能力

预览不是单纯显示网页。一次字段追踪由四部分配合完成，缺一不可：

| 环节 | 位置 | 作用 |
|---|---|---|
| 编译期标记 | `launcher-inspector-plugin.mjs`，启动服务时用 `--config` 注入 | 给模板元素、表格列和表单项写入源码行列 |
| 页面内脚本 | `debug-hook.js` | 从 Vue 组件实例读取源码标记、父子传参和当前值；抓取请求、日志和路由 |
| 静态分析 | host 的 `source-resolver.cjs`、`source-trace.cjs` | 从绑定字段经变量、计算属性、写入、函数、Pinia、父组件传参追到接口字段 |
| 对照与界面 | `value-compare.js`、`phone.js`、`detail.html` | 比较接口值、前端数据和页面显示并给出结论；追不到时按值反查 |

各项能力在 WKWebView 中的情况：

| 能力 | 结论 |
|---|---|
| 元素 → 源码、字段 → 接口、三方值对照、按值反查、响应字段 → 页面使用处 | 实测可用 |
| 点选元素、路由上报、fetch / XHR 抓包、定位桥接 | 实测可用 |
| 控制台日志 → 源码 | 能抓到日志，但行号指向上一层调用者，需要修改 |
| 日志级别、过滤、请求对比、基准、cURL、导出、接口源码、接口文档对照 | 逻辑在外壳和 host 中，与预览内核无关；其中基准、接口文档和详情窗口要用 Rust 重写原生部分 |
| 存储查看与清理、收藏、历史、机型与安全区、小程序二维码 | 逻辑与内核无关，待验证 |
| 剪贴板文件、下载、对话框、文件选择、右键菜单 | 需要用 WebKit 接口重写，待验证 |
| 网络限速 | 无法等价实现 |

实测方法：在独立的隐藏 WKWebView 中注入未修改的 `debug-hook.js`，仅模拟 CEF 的配置、事件和定位接口，再调用现有 host 分析代码。

- 门店页：采集 39 个位置，25 个有追踪步骤，14 个追到接口；16 条接口链路的对照结果为 9 条一致、4 条有合理原因、3 条信息不足。
- 首页：采集 30 个位置，26 个有追踪步骤，0 个追到接口。原因是动态加载和动态键名超出静态分析范围，与内核无关；按值反查对其中 25 个给出 7 个「很可能」和 11 个「可能」。
- 后台只测到登录页，登录后的表格列和表单追踪待验证。
- 启动器现有的 102 项测试全部通过。

日志定位偏移的原因：`logLocation` 固定跳过堆栈第一行。V8 的第一行是 `Error` 标题，WebKit 没有标题行，跳过的正是真正的调用位置。改为只跳过不含地址的标题行即可，两种内核都适用。

追踪依赖 Vue 3、Vite、Element Plus 和特定的请求封装、表格封装写法。开源版对其他技术栈只能提供抓包、日志、元素和样式，不能承诺字段追踪；登录态键名、业务码规则、组件名单和接口文档地址都要移到用户配置。

## 4. 交互

### 4.1 Tab 划分

原来的每个窗口对应一个 Zed Tab，各自唯一：

| Tab | 唯一键 |
|---|---|
| 项目启动器 | 固定一个 |
| 双品牌 H5 预览 | 一个，内部左右两栏 |
| 后台预览 | 每个项目一个 |

再次打开时激活已有 Tab。这样可以让代码、启动器和预览任意分屏；如果全部塞进一个 Tab，就无法并排查看。唯一性以 Workspace 为范围，Tab 不支持「复制到分屏」。

Tab 隐藏 5 分钟后释放网页、保留路由，与现有行为一致；再次显示时重建。

### 4.2 快捷键

`NativeView` 获得焦点时，按键默认先给网页，网页不用的再交给 Zed。必须始终有效的操作用 `reserve_action` 提前截获。

| 按键 | 范围 | 行为 |
|---|---|---|
| ⇧⌘M | 全局 | 打开或聚焦启动器 |
| ⌘P、⇧⌘P、⌘W、⌘, | 网页内 | 保留给 Zed |
| ⌘1 / ⌘2 / ⌘3 | 仅启动器和预览 Tab | 打开 H5 / 管理后台 / 商户后台 |
| ⌘J、⌘K、⌘R | 仅预览 Tab | 调试面板、元素选择、刷新 |
| Esc | 仅预览 Tab | 关闭详情 → 关闭菜单 → 退出选择；**不关闭 Tab** |
| ⌘C / ⌘V / ⌘X / ⌘A / ⌘Z | 网页内 | 留给网页 |

工具内快捷键限定在 `ProjectLauncher` 键位上下文，不影响编辑器中的原有绑定。

⇧⌘M 有两处冲突：

- Zed 默认绑定为打开诊断面板。集成后改由命令面板或状态栏打开诊断。
- 独立版启动器以独占方式注册了系统级 ⇧⌘M，运行期间 Zed 收不到。两边同时使用时，需要改掉其中一个。

### 4.3 源码跳转

`open-source` 不再调用外部 `cli`：

1. 用发起请求的 Tab 确定项目，不信任页面传来的项目 ID。
2. 解析符号链接，确认文件存在且位于该项目目录内。
3. 在相邻分屏调用 `Workspace::open_abs_path`，没有分屏则在右侧创建。
4. 转为 `Editor` 后，用 `go_to_singleton_buffer_point` 跳到行列；行列由 1 起始换算为 0 起始。

失败信息返回给网页显示。

## 5. 代码结构

```text
crates/project_launcher/
  Cargo.toml
  src/
    project_launcher.rs   入口、action、Tab 唯一性
    launcher_item.rs      workspace::Item 实现、生命周期
    web_view.rs           唯一的 unsafe 与 AppKit/WebKit 边界
    bridge.rs             消息校验和分发
    host.rs               Node 进程与消息帧
    config.rs             用户配置
    api_schema.rs         接口文档解析
```

对现有文件的改动：

| 文件 | 改动 |
|---|---|
| 根 `Cargo.toml` | 成员和依赖声明 |
| `crates/zed/Cargo.toml` | 一条依赖 |
| `crates/zed/src/main.rs` | 一行 `project_launcher::init(cx)` |
| `assets/keymaps/default-macos.json` | 快捷键 |
| `assets/locales/zh-CN.json` | 命令和标题译文 |

桥接要点：

- 每个网页对应一个 Rust 端会话，记录所属项目、类型和允许的来源；身份不从 `NSWindow` 推断。
- 保留现有校验：`native` 只接受主框架的本地文件页面，其他通道只接受配置中的本地来源。
- WebKit 回调可能发生在 GPUI 更新过程中，统一投递到前台任务再更新实体，避免重复借用导致 panic。
- host 调用放在后台执行；错误返回网页，不静默丢弃。

## 6. host 与配置

### 6.1 host 改动

向启动器仓库加两个向后兼容的能力，不设置时行为不变：

- `LOCAL_LAUNCHER_CONFIG` 指定配置文件，`host.cjs` 和 `worker.cjs` 都读取。
- 进程特征和端口从项目配置读取，替代按业务 ID 硬编码。

`LOCAL_LAUNCHER_RUNTIME_DIR` 已经支持。Node 由 Zed 按配置路径启动，不依赖文件首行。

### 6.2 运行目录兼容

默认仍用 `~/Library/Application Support/LocalProjectLauncher/runtime`。

前三期直接使用启动器仓库里的 host，worker 路径不变，正在运行的服务可以直接识别。第 4 期把 host 收进 Zed 后路径会变，届时要把新旧 worker 路径都登记到 `worker-paths.json`，否则两边会互相认不出对方启动的服务。

该目录还存有其他工具的凭据文件，集成代码只读写自己用到的文件，不遍历目录。

### 6.3 用户配置

位置：`~/.config/zed/project_launcher.json`。仓库只提供脱敏示例。

```json
{
  "launcher_root": "/path/to/local-project-launcher",
  "node_path": "/path/to/node",
  "api_docs_url": null,
  "projects": [
    {
      "id": "example-web",
      "name": "示例项目",
      "directory": "/path/to/project",
      "command": "npm run dev",
      "url": "http://127.0.0.1:5173",
      "preview": "desktop",
      "process_pattern": "vite"
    }
  ]
}
```

配置中的 `command` 会通过 shell 执行，所以第一版**不读取工作区内的配置**，避免打开陌生仓库时带入命令。以后要支持，必须接入 Zed 的工作区信任机制。

## 7. 开源边界

- 新 crate 使用 `GPL-3.0-or-later`。启动器代码并入前，需要确认你有权以该许可证发布。
- 不进入仓库：真实项目配置、`signing/`、品牌资源、内部接口地址、业务端口和路径。
- 第 4 期并入网页和 host 前，按关键词扫描一遍，并用示例项目验证。
- 如果以后分发 CEF，需要附带它的许可证和 CREDITS 文件。

## 8. 分期

| 期 | 内容 | 通过标准 |
|---|---|---|
| 0 技术验证 | 最小 crate：⇧⌘M 打开一个加载测试页的 Tab | 命令面板、右键菜单和下拉框盖住网页；分屏、拖拽 Tab、全屏正常；中文输入法正常；⌘P 和 ⌘W 有效；独立的 WKWebView 能预览一个 H5 页面，并从登录后的后台表格列追到接口和源码 |
| 1 启动器 | 列表、启停、日志、配置文件 | 与独立版显示相同的服务状态；关闭 Zed 后服务仍运行 |
| 2 预览与追踪 | 实现 `cef-*` 桥接协议；抓包、日志、元素检查、字段追踪、反向查找、定位、存储、下载、对话框 | 按 3.4 的清单逐项与独立版对照；同一元素的追踪结果一致 |
| 3 编辑器联动 | 源码跳转、快捷键、路由恢复、闲置释放 | 从页面元素跳到相邻分屏的正确行列 |
| 4 开源整理 | 并入网页与 host、脱敏、示例和文档 | 没有启动器仓库的机器也能运行示例 |
| 5 CEF（可选） | 单独立项验证 | 先证明应用协议、帧率和内存可接受，再决定是否做 |

第 0 期任一项不通过就停下来重新评估，不进入第 1 期。

自动测试覆盖消息帧编解码、来源校验、路径越界、配置解析和 Tab 唯一性。GPUI 的测试窗口支持挂接 `NativeView`，Tab 生命周期也可以测试；网页渲染和输入法需要手动验证。

## 9. 待确认

1. 第一版预览用 WKWebView，CEF 后置，是否接受？
2. 每个预览单独一个 Tab，是否符合预期？
3. ⇧⌘M 是否从诊断面板改给启动器？
