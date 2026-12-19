# AGENTS.md（DeepSeekPendant）

> DeepSeek 余额桌面挂件（Tauri v2 / Windows x64）。源码在 `src-tauri/`，前端是单文件 `web/index.html`（无 npm 前端依赖，用 `window.__TAURI__` 全局）。
> 仓库：https://github.com/iigzx/DeepSeekPendant

## 构建策略（重要）

**默认只编「免运行时」两个包，快；发版才出全部四个包。**

- 快速路径（默认）：`webviewInstallMode = skip` → 产出 `portable.zip` + `setup.exe`，约 2–4 分钟（有 Rust 缓存时）。
- 完整路径：额外编 `offlineInstaller`（内嵌 WebView2 离线运行时，需下 ~285MB）→ 产出 `portable-withRuntime.zip` + `setup-withRuntime.exe`，多约 13 分钟。
- 触发规则（`.github/workflows/build.yml`）：
  - **推 `v*` tag** → 自动走完整路径并创建 Release。
  - **手动 `workflow_dispatch`** → 默认快速路径，只上传 workflow artifact（不出 Release）；勾选 `full=true` 才走完整路径 + Release。
- 结论：迭代调试时不要打 tag，用 Actions 页面手动 Run workflow 拿 artifact；确认稳定后再打 tag 出四包。
- 快速构建后自动运行 `cargo test --release --lib`：覆盖轨道/展开几何和旧配置迁移，CI 必须通过才进入打包上传。

## 复用坑（都是踩过的）

- `tauri.conf.json > build.frontendDist` **必须指向独立目录**（本项目是 `../web`）。指到项目根会把 `src-tauri/`、`target/`、`node_modules/` 一起当静态资源，bundler 直接报错。
- `tauri-plugin-autostart` 的扩展方法名是 **`autolaunch()`**，不是 `autostart()`。
- Tauri v2 **没有 `WebviewWindow::set_opacity`**；透明度改用前端 `document.body.style.opacity` 实现。
- 二进制要调用 lib 时必须声明 **`[lib] name = "deepseek_pendant_lib"`**，否则 `main.rs` 里 `deepseek_pendant_lib::run()` 报 E0433。
- 原生 `data-tauri-drag-region` 需要额外 ACL 权限；本项目改用 **JS `invoke('start_dragging')`** 拖动（已验证可用）。
- 私有仓库的 release 资产直链未授权会 404；`gh release download` 大文件可能 HTTP2 GOAWAY → 用 `GODEBUG=http2client=0` + `gh api` 带 `Accept: application/octet-stream` 下载。
- 本机 Watt Toolkit 常把 `api.github.com` 整域名掐成 502（github.com 页面仍通）→ 构建进度改用 release/actions **页面** grep 判断。

## 功能要点

- 数据源：`GET https://api.deepseek.com/user/balance`（Bearer API Key）。
- 配置文件 `config.json`：exe 同级优先，只读则回退 `%APPDATA%\DeepSeekPendant\`；API Key 做 XOR+base64 简单混淆。
- 经典深色皮肤（`deepseek`）：贴边自动隐藏（火绒式），`src-tauri/src/dock.rs` 的原生控制器独占光标检测、动画、拖拽松手判定和 700ms 隐藏宽限；前端不轮询、不维护隐藏定时器。拖到屏幕左右边缘 90px 内松手才吸附；隐藏时隐藏卡片本体，在 16 DIP 的可视露出区内贴屏幕边缘放置 DeepSeek 蓝（`#4d6bfe`）不透明小胶囊：**12×48 DIP、圆角 6 DIP，四角全圆；内部白色握芯 2×16 DIP，同样全圆**，不发光、无阴影、无渐隐。右贴边用 `left:4px`、左贴边用 `right:4px` 保证胶囊贴屏幕实边且完整可见；光标靠近露出区 32 DIP 内展开，离开后收回。启动时若上次为贴边状态则保持隐藏，只留胶囊。浮动卡片无外阴影，贴边滑出时也无外圈光晕或蓝描边。以下卡片展开、收起、经典隐藏轨道均指此皮肤。
- Deepy 小鲸鱼皮肤（`deepy`，用户 2026-12-19 实机纠正版）：**不是带鲸鱼装饰的卡片，而是常驻桌面的纯像素鲸鱼**。整张经典卡片、余额面板、隐藏态竖轨和胶囊全部不渲染；只有 42×30 像素网格按 56×40 DIP（150% DPI 为 84×60 物理像素）绘制的小鲸鱼，无底板、无外框、无光晕。`web/deepy-sprites.js` 是内嵌的派生像素帧（授权见 `THIRD_PARTY_NOTICES.md`），无网络素材。它可悬浮在桌面任意位置，不像经典卡片自动隐藏；新建且没有旧几何时原生放在右缘、距工作区顶 12 DIP，已有经典锚点/自由位置则沿用后统一按鲸鱼舞台存储。右键鲸鱼打开同一套原生贴边菜单（在透明舞台内选皮肤/设置）。默认持久帧 idle、每三次循环喷一次小水柱，空闲时偶发眨眼摆尾；点一下触发 tickle 爱心动画，**按住左键移动 ≥4px 才拖拽**，拖拽前等气泡淡出并缩回舞台再由原生移动鲸鱼，拖至左右 90px 内松手可贴边（保持可见不隐藏），否则自由悬浮并保存 `floatX/floatY`，重启恢复；贴边保存 `edgeDock/dockMonitor/dockY`。**悬停检测只由原生 tick 负责**：鲸鱼命中框是屏幕空间的 56×40 DIP（`COMPANION_WHALE_*`，下沿贴舞台底），按固定锚点推算，不随透明舞台生长/收缩的瞬态窗口矩形移动；仅在进入/离开时发 `companion-hover` 事件。前端不再监听 DOM `pointerenter/pointerleave/blur` 或轮询光标，只响应原生事件；透明窗口只横向扩展，鲸鱼位置不动，气泡出现在上方：总余额、币种与金额、上次刷新/加载中/获取失败；离开后先等气泡淡出（160ms）再收回静止舞台。刷新时鲸鱼思考→成功开心/失败叉眼，拖拽有专属动画。
- Deepy 原生几何：`web/index.html` 的 `PET_SIZES.rest = 64×74 DIP`、`peek = 196×74 DIP`；透明舞台余量留给上方 26 DIP 气泡。`dock.rs` 的 `COMPANION_REST_W_DIP = 64`、`COMPANION_PEEK_W_DIP = 196`，宽度必须和前端同步。`DockState.companion` 让原生 tick 永不自动隐藏鲸鱼；`companion_right: Option<i32>` 仅用于“向右空间不足而向左开气泡”的浮动鲸鱼，重锚右缘固定；右贴边固定舞台右缘为 `work.right - GAP_DIP`、左贴边固定舞台左缘为 `work.x + GAP_DIP`，均让 CSS 用相反侧 `2px` 锚定鲸鱼，气泡横向展开而鲸鱼不漂移。`DockSnapshot.companionGrowLeft` 驱动 `body.pet-grow-left`。`set_companion_mode(enabled)` 是异步命令（遵守下方锁规则），只切换原生 companion 语义与定位，不自行换尺寸；`load_config` 的 `skin="deepy"` 让启动时 `initialize` 先按 64 DIP 宽定位再显示。前端 `syncPetWindow` 调用串行 `resizeWindow`，等原生真实尺寸改变后才加 `pet-peeking` 显示气泡；`companion_hovered` 是原生布尔状态，拖拽结束重臂，切皮肤重置，同一状态不重复 emit。**禁止用 DOM pointerenter/leave、WebView blur 或读数瞬态 window rect 驱动悬停**：Windows 在改变透明窗口宽度时会派发瞬态离开/失焦事件，形成宽度在 96↔294px 间高频震荡的反馈环（2026-12-19 实机复现）。窗口失焦不再额外缩回；只有真实光标离开鲸鱼命中框才淡出。切换皮肤先保存，失败回滚显示；`deepy → classic` 关闭 companion 并恢复经典卡片，`classic → deepy` 保留记录位置并缩成鲸鱼舞台。`DeepySkin` 的 idle-spout 循环结束必须回到可无限循环的 idle，不能只播一次就停帧。
- 展开/收起与右键菜单：右键菜单、设置 Key 弹窗通过 `set_ui_blocked(true)` 阻止控制器自动隐藏；窗口按需扩大并限制在工作区内，菜单用 `get_cursor_viewport` 的真实光标坐标定位，关闭后恢复原卡片尺寸。展开即时完成；**收起是 300ms 的面板收缩动画**：`collapseCard()` 用 Web Animations API 从 214×186 DIP 平滑缩到 190×64 DIP，缓动 `cubic-bezier(.4,0,.2,1)` 先缓起、中段加速、尾部收稳，同时详细区在 200ms 内以 `ease-out` 淡出上移并被逐步裁切。右贴边显示态下原生重锚固定窗口右边，所以动画同步把卡片左缘从 5 DIP 移到 29 DIP（右缘固定），让最终原生 resize 无跳变；浮窗和左贴边固定左上角。`collapsePromise`/`expandPromise` 串行化过渡，原生 `dock-collapse-request`、拖拽、菜单贴边共用同一次动画和 resize；`fill:'forwards'` 保持紧凑盒到原生窗口缩完才交还普通 CSS。系统设置“减少动态效果”时直接 Native resize。原生控制器仍须等真实窗口回到紧凑高度才允许隐藏。
- 右键菜单：刷新 / 打开用量页 / 刷新间隔 / 设置 Key / 清空 Key / 开机自启 / 透明度 / 外观皮肤（经典深色 / Deepy 小鲸鱼） / 贴左 / 贴右 / 取消贴边 / 退出。
- 开机自启菜单反馈：该行是 `role="menuitemcheckbox"` 的带状态复选项，始终显示系统报告的状态——开启为蓝底白勾 +「已开启」，关闭为空心圆 +「已关闭」，异步操作显示省略号 +「切换中」，调用或保存失败显示红色感叹号 +「设置失败」2.4 秒。点击该行**不关闭菜单**，先 `set_autostart`，成功后用 `get_autostart` 回读实际状态、同步 `cfg.autostart` 并保存；其他菜单命令仍按原路径立即收起菜单。右键浮窗时菜单弹出导致窗口向左让出空间的现有几何行为是保留特性，不改 `showCtx` / `resizeWindow`。

## 实机验收记录（2026-12-18）

- 环境：Windows x64、150% DPI、2560×1600 主屏。安装 `f8dd830` 的 release 快速包，旧配置迁移后原 Key、刷新间隔、透明度、自启设置保留。
- 真实鼠标：靠近右轨展开、移开隐藏、再次靠近展开；从右侧拖到中间松手得到浮动窗口 `(1044,658) 300×111`，游标移远后仍保持浮动；拖回右边缘松手记录 `dock edge=right y=470`，再移开后窗口位于 `(2536,470)-(2836,581)`，仅右侧可见 24px 含蓝紫轨道，配置恢复 `edgeDock=right` 并清空 `floatX/floatY`。
- 运行中挂件：右键菜单正常显示，点击「刷新余额」后计时重置、余额更新，菜单关闭后窗口由 `450×630` 收回到右锚定的 `300×111`。最终进程 `Responding=True`。
- 最终视觉：初版蓝紫发光条、深灰中性握条均被用户否决；最终保留 DeepSeek 蓝，并把白色握条从 4×34 缩至 3×24 DIP，用户确认颜色与尺寸可以。
- 冻结根因（2026-12-19 实测）：用户所谓「崩溃」是进程仍存活但 `Responding=False`，无 Application Error/Hang 事件。后台 `dock::tick` 持 `DockShared` 互斥锁调用 `set_position` / `emit_state`，这些操作同步派发到主线程；主线程上的同步 `resize_window` / `set_window_size` 或托盘回调又等待同一把锁，形成 ABBA 死锁。修复：所有可能获取 dock 锁的命令声明为 `async`，让 Tauri 在主线程之外执行；托盘点按回调把锁态处理 `spawn` 到工作线程。**以后新增会碰 `DockShared` 的命令或主线程回调，必须保持同样的锁顺序，禁止主线程持锁等后台或后台持锁等主线程。** 修复版 `95d1327` 经 CI 编译/单测和用户反复展开、收起、右键菜单实机回归，`Responding=True` 且无新崩溃/挂起事件。
- 收起动画与小胶囊（2026-12-19，提交 `5bc3095`）：用户实机确认修复版能自动缩回紧凑高度，但要求面板收起有过渡动画、握条再小且四角全圆。新渲染实测右轨可见像素盒 `(6,20)-(24,92)` 即 18×72 物理像素（150% DPI 下 12×48 DIP），逐行透明度在顶部/底部均从 8px 宽向中间 18px 渐宽，四角均为圆弧；白色握芯居中、2×16 DIP。实际屏幕捕获（约 15ms 取样，180ms 动效命中 8 个连续变化帧）显示右贴边卡片的可见高度从 279px 平滑过渡到 96px（中间实测约 190→158→116→109→103→100→97→96px），右边保持固定，无末尾横跳。随后由原生 resize 接管同一紧凑矩形，用户再次真实“展开→移开鼠标”确认先平滑收紧淡出、再贴边收回小胶囊；最终日志 `hide edge=right`，原生 rect `(2536,254)-(2836,365)` 为 300×111，进程 `Responding=True`，10 分钟内无新 Application Error/Hang。
- 放慢节奏（2026-12-19，提交 `2ac7a3b`）：用户实机反馈 180ms 仍太快。保持右缘锚定、串行过渡和减少动态效果分支不变，只把卡片收缩改为 300ms / `cubic-bezier(.4,0,.2,1)`，明细淡出 120→200ms。CI run `50432981707` 成功，快速包安装后 SHA-256 `E241E0A6C0AB486FB39EA9316F5F5A18D28F861D92D000E5F8A73136D79D4115`。约 10ms 屏幕取样命中 frame93–115 共 23 个连续几何档位：279→277→274→268→259→251→229→202→195→170→156→143→133→125→119→113→109→105→102→100→99→98→97→96px；最先与最后可见几何变化相隔约 0.262 秒（配置时长 300ms，含首尾采样边界），右缘坐标保持不变，之后原生 resize 接管。用户再次真实“悬停展开→移开鼠标”确认新节奏下平滑收回小胶囊，最终 PID 35680 `Responding=True`、rect `(2536,254)-(2836,365)`、`hide edge=right`，Key 与设置保留。
- 开机自启实现：官方 `tauri-plugin-autostart` v2（当前 2.7.0 依赖 `auto-launch` 0.6.x）；`setup()` 用 `current_exe()` 取安装 exe 路径，`init(..., None)` 不带启动参数。Windows `enable()` 在 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 写 `REG_SZ` 值 `DeepSeekPendant = "<安装 exe 的带引号绝对路径>"`，并把 `HKCU\...\Explorer\StartupApproved\Run` 的对应值写为 `02-00-00-00-00-00-00-00-00-00-00-00`（启用）；`disable()` 删除 Run 值。登录后由 Explorer 启动，无管理员权限、服务、计划任务或启动文件夹副本。设置菜单先调用 `set_autostart` 成功再保存 `config.autostart`；界面初始化用 `get_autostart` 读取实际状态；Rust `setup()` 在 `cfg.autostart=true` 时每次启动都会再 `enable()`，更新当前 exe 路径并重新标记启用，所以仅在任务管理器禁用而后手动打开挂件会被再次启用，应从挂件菜单关闭。实机检查：配置 `autostart=true`、HKCU Run 路径正确、StartupApproved 为启用，HKLM 无对应值、无计划任务、启动文件夹无副本。exe 当前未做 Authenticode 签名，分发时建议签名以减少 SmartScreen 警告；签名不是该自启方式的前提。
- 自启菜单状态实测（2026-12-19，提交 `4fe35de`）：CI run `50434804422` 成功，安装 exe SHA-256 `C3D16F5FF3E1E66E69328BEE75496BAB45E57B165DBF108371B1CB0277F7A477`。实际打开右键菜单，开启时显示蓝底白勾与「已开启」，点击一次后菜单保持打开并变为空心圆与「已关闭」；此时 HKCU Run 值已删除、`config.autostart=false`、`get_autostart` 回读为关闭。再次点击变为带勾「已开启」，HKCU Run 恢复正确带引号路径、`config.autostart=true`。随后点击「刷新余额」，菜单照旧关闭且原生窗口从 `450×630` 回到 `300×111`，进程响应正常；未改动浮窗右键让位的任何几何逻辑。
- 纯鲸鱼与悬停稳定性实测（2026-12-19）：纯像素宠物功能提交 `87d8da1`、CI run `50441073931` 成功；安装版实际桌面捕获确认透明无底板，只显示 84×60 物理像素鲸鱼，点击出现爱心、右键菜单为深蓝主题且「Deepy 小鲸鱼」有勾、点「刷新余额」菜单关闭后出现绿色对勾与闪光。**但旧实现真实悬停会左右抖**：约 16ms 采样记录到 96×111、右锚定的 294×111 和向右伸出的 294×111 舞台在高频切换，光标实际停在鲸鱼上（不是用户手抖）。根因是 DOM `pointerenter/leave`、失焦与瞬态窗口矩形形成反馈环；现由原生 tick 按固定屏幕锚点单点检测并仅发边沿事件。修复 `0ec8f1b` 经 CI run `50445094242` 编译、Rust 单测、打包全成功，`fast` rolling prerelease 更新；安装便携包 exe SHA-256 `419D837BDE18A957133E6DD2918F2A72C62724050EAD8D6CFFD9CE43AAFAD6CB`。新版真实鼠标停在鲸鱼上约 2.1 秒，30 次采样原生矩形始终为 `(2257,336)-(2551,447)` 294×111、光标固定 `(2491,436)`，显示「总余额 ¥2.20 · 1 分钟前」；移开后回到仅鲸鱼的 `(2455,336)-(2551,447)` 96×111。用户实际拖动经过多个浮动位置并贴回右缘，日志记录 `companion float x=261/1443/1869/1751` 与 `companion dock edge=right y=336`，配置保留 Key、刷新3分钟、透明度1、自启开启、皮肤 deepy、`dockY=336` 且浮动坐标为 NULL；最终 PID 9620 `Responding=True`，近10分钟无挂件崩溃/挂起事件。
- 正式版本（2026-12-19）：`package.json`、`src-tauri/Cargo.toml`、`src-tauri/tauri.conf.json` 统一升为 `0.1.3`，提交 `8971b4e`，推送 `v0.1.3` tag 触发完整构建与正式 Release（此前正式版 `v0.1.2` 不含纯鲸鱼）。正式发布状态与最终四包校验见仓库 Releases 页面。

## 约定

- 改完跑静态校验：抽出 `<script>` 用 `node --check`；`tauri.conf.json` 用 `json.load` 验证。
- 本地无 Rust 工具链，编译交给 GitHub Actions。
- UI 设置（Key、刷新间隔、透明度、开机自启）与窗口几何分锁保存；前端只提交 UI 字段，旧配置 `x/y/edgeDock` 由 `AppConfig` 自动迁移到 `floatX/floatY/dockMonitor/dockY`，不丢 Key。驱动和控制面板操作需系统前台输入时用 `computer-use`；本会话 Windows 拒绝前台激活时不要用脚本伪造输入，应如实记录未完成的交互项。
