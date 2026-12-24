# Boundless 全量自动化测试方案

> 版本：2026-09-06 · 适用分支：main
> 配套脚本：`scripts/e2e/`（macOS UI 自动化工具链）
> 测试执行记录：`docs/test-logs/`（每轮完整循环：运行→分析→修复→回归）

---

## 1. 目标与原则

1. **回归零逃逸**：任何已修复的 bug 必须留下一个自动化用例（回归测试优先）。
2. **测试金字塔**：单元（快、多）→ 集成（中）→ 渲染断言（中）→ UI E2E（少、关键路径）→ AI 评测（夜间/手动）。
3. **确定性优先**：渲染几何必须种子确定（`el.seed`），凡是能脱离 GPU 断言的，不下沉到像素层。
4. **平台差异显式化**：开发主平台 macOS；CI 单测在 Windows（`ci.yml`）。平台专属行为（手写笔、路径 fill 渲染差异）单独标注，不混入通用用例。

## 2. 现状盘点

### 2.1 已有测试分布（271 个 `src/**` 内联单元测试 + 5 个 `tests/integration.rs` 集成用例）

| 模块 | 数量 | 覆盖要点 |
|---|---|---|
| `ai/eval.rs` | 29 | 黑板报/水墨/思维导图/幻灯片四套 rubric 评分、replay 语义 |
| `scene/element.rs` | 25 | 命中测试（形状/曲线/位图）、serde 往返、rescale、顶点编辑、飞白宽度并行 |
| `render/rough.rs` | 17 | 各形状出路径、种子确定性、逐线渐变上色、飞白密度、曲线线型、图片无矢量几何 |
| `ai/tools.rs` | 16 | 工具参数校验（尺寸/点数/思维导图树/气泡）、pose 与气泡 op 构造 |
| `ai/canvas_ops.rs` | 15 | op serde 往返、颜色解析（hex/数字/null）、文本反转义 |
| `render/raster.rs` | 14 | 像素笔刷不透明度/裁剪、水彩与飞白对比、增量光栅与全量一致、缓存指纹 |
| `scene/mindmap.rs` | 13 | 布局不重叠、连线不交叉、双侧均衡、确定性、大图缩放 |
| `scene/templates.rs` | 13 | 模板存取、盖章变换（平移/缩放/镜像/倾斜）、孤儿标签降级、重叠警告 |
| `ink/collector.rs` | 13 | 抽稀随缩放、速度压感、硬件压感覆盖、笔尾收细、宽度比并行 |
| `ai/panel.rs` | 13 | 工具步骤气泡/芯片文案、思考状态、结果追加 |
| `render/cache.rs` | 12 | 指纹对每个样式字段敏感、几何/文本缓存命中 |
| `ink/outline.rs` | 10 | ribbon 轮廓闭合、宽度保持、退化输入、圆点直径 |
| `ai/store.rs` | 8 | 会话 JSONL 追加/加载、按板分组、`BOUNDLESS_HOME` 覆盖 |
| `scene/mod.rs` | 7 | 场景文件往返、旧版兼容、topmost 命中、z 序四操作 |
| `assets.rs` | 6 | 资产唯一命名、自动建目录、解码缓存、BGRA 换序、损坏返回 None |
| `platform.rs` | 6 | 笔指针分类、压力归一/钳制、橡皮尖、过期样本 |
| `ink/smooth.rs` | 6 | EMA 平滑核函数、抖动抑制、收敛性 |
| `ink/pressure.rs` | 6 | 速度压感单调性、宽度比区间、硬件压力端点 |
| `text.rs` | 5 | UTF-16 映射（CJK/emoji）、编辑会话、IME 组词 |
| `scene/pages.rs` | 5 | 比例解析、横向无重叠排布、page_at、按尺寸反推比例 |
| `ai/skills.rs` | 5 | frontmatter 解析、内置技能全部可解析、路由规则进系统提示 |
| `workspace.rs` | 4 | 扫描排序与跳过数据目录、新建板/文件夹、路径归一 |
| `ai/client.rs` | 4 | 工具步骤字段向后兼容、JSONL 往返 |
| `camera.rs` | 3 | 世界↔屏幕往返、缩放锚点固定、缩放钳制 |
| `updater.rs` | 3 | 清单解析、版本比较、签名校验往返 |
| `render/mod.rs` | 3 | 句柄缩放锚点、曲线中点几何 |
| `board.rs` | **3** | ⚠️ 9333 行的巨型模块（UI/交互/操作应用核心）只有 `fit_image` / `apply_fill_style` / `now_line` 三个纯函数被覆盖 |
| `history.rs` | 2 | undo/redo 往返、新变更清空 redo 栈 |
| `ai/log.rs` | 2 | 事件序列化、run 生命周期写入顺序 |
| `ai/agent.rs` | 2 | 消息类型转换、运行时上下文只注入一次 |
| `ai/settings.rs` | 1 | 配置文件加载 |

### 2.2 已有基础设施

- `ci.yml`：Windows 单测 + release 缓存预热（push main / PR）。
- `scripts/`：`package-macos.sh`（打包）、`win-test.ps1`、`test-text.ps1`（Windows 手工脚本）。
- `ai/eval.rs`：**现成的无头评测引擎** —— `replay()` 把 `CanvasOp` 序列重放为 `VirtualCanvas`，rubric 打分。这是 AI 生成质量回归的基座。
- macOS UI 自动化经验（已验证可行，无 AX 树）：`screencapture -x`（2880×1800 retina）+ PIL 像素统计（墨迹亮度 <130、描边框 ~200-228、白底 ≥242）；CGEvent 点击必须 **down→up 间隔 ≥60-80ms**；`osascript key code`（Esc=53、F5=96）；用户画板在 `~/.boundless/workspace/*.boundless`，`app.json` 的 `last_board` 只能在应用退出期间修改。

### 2.3 主要缺口

1. `board.rs`（9333 行：指针交互、op 应用、工具栏、页面、演示、自动保存）仅 3 个测试，且只覆盖抽出的纯函数。
2. `tests/integration.rs` 已有 5 个用例，但跨模块矩阵仍不全（§4.2 中 I-SC-002 / I-WK-002 / I-AI-001 等仍待建）。
3. 渲染断言已补指纹参数化矩阵与渐变色标，仍缺包围盒/顶点密度等几何属性断言（§4.3）。
4. UI E2E 已沉淀为 `scripts/e2e/`，但只实现了 e2e-001/002/007（§4.4 其余用例待建）。
5. CI 无 macOS 作业、无 clippy/fmt/覆盖率门禁。

## 3. 分层架构

```
L5  AI Agent 评测      eval rubric 扩展 + 录制回放 + 真实模型冒烟（夜间/手动）
L4  UI E2E (macOS)     scripts/e2e：真实进程 + 截图像素断言（冒烟 + 关键路径）
L3  渲染断言           ReadyPath 几何/颜色断言 + 指纹参数化矩阵 + 性能预算
L2  集成 (tests/)      serde 兼容矩阵、资源存储、历史×场景、工作区文件 IO
L1  单元 (src/**)      纯函数：几何、布局、解析、状态机（现状主力，继续补缺）
```

失败成本越高、跑得越慢的层放越少用例；每层可独立运行：`cargo test`（L1-L3）、`cargo test --test integration`（L2）、`python3 scripts/e2e/scenarios.py`（L4）。

---

## 4. 测试用例总表

标记说明：状态 = ✅已有 / 🆕待建；优先级 = P0（提交门禁）/ P1（每日）/ P2（每周/夜间）。
用例编号规则：`<层>-<模块>-<序号>`，模块缩写：RD=render、SC=scene、BR=board、AI=ai、WK=workspace、TX=text、PF=platform、UP=updater。

### 4.1 L1 单元测试补缺（`cargo test --lib`）

#### 4.1.1 渲染（RD）

| ID | 用例 | 操作 | 断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| U-RD-001 | 五种 fill_style 出图 | 矩形×{hachure,dense,solid,watercolor,gradient} 生成 `paths_for_element` / `world_geometry` | 全部非空；线/密 = FillSketch（排线）；实/渐 = 一道 FillPath 真填充；彩 = 带各自透明度的 FillPath 淡彩层（供 `render::wash` 光栅化） | P0 | ✅（2026-11-25 更新期望表：「FillPath 不可见」的旧结论源自坏掉的 fill_repro 探针） |
| U-RD-002 | 渐变 = 一道真渐变面 | 用户真实元素（黄底椭圆+飞白）world_geometry | 恰好一道 FillPath、零 FillSketch；paint 输出恰一个 180° LinearGradient | P0 | ✅（2026-11-25 重写为 `gradient_fill_is_one_real_gradient_surface`） |
| U-RD-003 | fill_params 密度序 | 比较 hachure / dense 的 (gap, weight) | hachure gap > dense；实/渐/彩没有排线参数（彩的条目只给它的阴影定线宽） | P1 | 🆕 |
| U-RD-004 | hachure 覆盖参数生效 | `hachure_gap/fill_weight/hachure_angle` 设定后几何 | 排线行数 = f(bounds/gap)；角度改变行方向 | P1 | 🆕 |
| U-RD-005 | dry_width 参数 | 飞白 dry_width=2.0 vs 0.2 | 主笔 PaintOverride.width 线性跟随 | P1 | 🆕 |
| U-WASH-1 | 栅格水彩：覆盖、柔边、外晕、边缘沉色 | `render::wash::rasterize`（200×100 矩形，2 px/单位） | 中心覆盖且为填充色；远处 alpha=0；轮廓处约半透、由内向外递减、无台阶；近边缘各通道明显深于中心 | P0 | ✅ |
| U-WASH-2 | 椭圆的水彩填满 | 椭圆元素光栅化（roughr 的椭圆轮廓绕两圈） | 中心覆盖：填充按非零环绕规则，偶奇规则只会剩一圈环 | P0 | ✅ |
| U-WASH-3 | 水彩缓存 | `WashCache::inline()` | 首帧不排队、元素静止一帧后才排队；移动元素复用同一张图；改样式、跨缩放档位才重做并回收旧图；持续缩放、持续变化的元素不光栅化；删除元素回收 | P0 | ✅ |
| U-WASH-4 | 后台光栅化 | `WashCache::new()`（线程池） | `work` 只投递和回收，不在调用线程光栅化；结果随后到达；为元素旧状态做的结果被丢弃 | P0 | ✅ |
| U-WASH-5 | 水彩走 board 的跨帧流程（GPU 读回） | `cargo run --example fill_repro -- wash`：隐藏窗口，两个彩矩形入 `Scene`，每帧按 board 的顺序 retain_scene → work → take_stale → 解析 → 贴图 → 画完 drop_image，直到水彩到位后读回像素 | 两块水彩到位且为各自颜色；与同一元素强画扁平替身的一帧相比：着色起点中位靠外 ≥2 逻辑像素、溢出段的淡入面积 ≥1 px、中心 60 px 见方的红色通道跨度多 ≥6；改样式后新水彩到位、旧纹理交给 drop_image；退出码 0。反向对照：只画替身时恰是这三项失败 | P0 | ✅（2026-11-25） |
| U-WASH-6 | 真实 app 渲染链路里的彩（GPU 读回） | `cargo run --example fill_repro -- app`：隐藏窗口的根视图是真实 `BoardView`（同 `src/main.rs` 的初始化与 `Root`），`BOUNDLESS_HOME` 指向一次性目录（不碰用户数据），打开一块合成白板：一个实心参照方块 + 带轮廓的彩矩形、彩椭圆，相机不在原点且缩放 125% | 读回帧里参照方块完整 → 建立世界→屏幕映射；两块水彩中心为各自颜色、内部有色阶变化；沿矩形的四条边各量 3 条线，水彩超出轮廓 −4～+11 世界单位（溢出量 + 手抖），**侧栏关闭和打开（画布平移）各测一遍**。反向对照（改 `resolve_wash`）：缩到 85%、平移 8～12 单位、放大 1.5 倍都必须失败 | P0 | ✅（2026-11-25） |
| U-CHAT-1 | 对话面板的虚拟列表（GPU 读回） | `cargo run --example fill_repro -- chat`：隐藏窗口的根视图是真实 `BoardView`，`BOUNDLESS_HOME` 指向一次性目录，聊天面板以停靠方式打开。先是一块没有对话的白板；再写入一段 30 轮的对话并走 `open_session` 打开；之后 `new_session_for` 新建对话；最后回到原对话发送一条消息——消息经真实 agent 发往探针在本机端口上起的模型替身（先回一次工具调用，再流式回复一个逐行增长的代码块） | 空对话：说明文字在对话区正中。打开对话：最新回复里的代码块在视口内。滚轮上翻 600px：代码块移出视口，底部正中出现环形「回到最新」按钮；点击后回到最新。新建对话：对话清空。发送后：输入框清空；回复流入时相隔片刻的两帧不同（内容在移动）；流式期间上翻后相隔片刻的两帧 100% 相同（视图不动）且按钮在；回复结束后点回去，代码块底部距输入框 16px（没有残留的空行）。在回复的代码块里拖选一行，回复下方出现「引用追问」按钮（宽随文字）；点击后引用以 `> ` 前缀填进输入框，接着输入的文字回车后一起发出（替身收到的请求体里引用和追问都在）。超过 4 KB 的回复在后台解析期间先显示骨架（首行位置 ≥60% 被占位填充），解析完成后是正文。AI 修改画布文本的步骤展开后是修改前后对照：先一段删除行的底色、再一段新增行的底色，视图底边紧贴最后一行（既不截断也不留空）；鼠标停在对照视图上滚轮仍滚动对话（「回到最新」出现）；AI 新建文本的步骤显示「新插入」的文字而不是对照。共 19 项。退出码 0。反向对照：`--break`（代码块放在第一条回复）退出码 1；把面板改成每帧滚到底，上翻三项失败；改成流式时不跟随，「跟随」一项失败 | P0 | ✅（2026-12-15，组件库版；原 12 项 2026-12-11） |
| U-RD-006 | 阴影渲染 | 带 `shadow` 的矩形 | 输出在最前多两组深色 opset，且几何被偏移 dx/dy | P1 | 🆕 |
| U-VP-1 | 可视区变化时的相机、提示条与工具栏（GPU 读回） | 隐藏窗口的根视图是真实 `BoardView`，`BOUNDLESS_HOME` 指向一次性目录，白板正中放一个品红色块。依次：开关目录、开关停靠的 AI 面板、把窗口从 1000×640 缩到 700×500 再放大；两边都开时点工具栏末尾的「···」。再放两个相距 1300×400 的品红色块，点缩放栏的「适配」后重复开合与缩放，最后 Ctrl+滚轮手动缩放 | 色块始终在可视区（两侧面板之间）的水平中心，偏差 0px；窗口缩放前后也是，放大后回到原位。提示条在工具栏下方、AI 面板左侧，不盖住面板顶部的按钮。「···」弹出放不下的按钮（图标 + 名称 + 快捷键）；Esc、点击画布空白处、再点一次「···」都能关闭，点其中一项则执行并关闭。1280 宽时工具栏保留 14 个按钮，1536 宽时全部显示。点过「适配」后，每次可视区变化两个色块都重新完整居中地放进可视区（两侧留白相等）；手动缩放后窗口再变化，缩放保持手动调后的值。反向对照：没有相机跟随时，窗口缩窄 300px 后色块偏离中心 150px | P1 | ✅（2026-12-11，一次性探针，未入库） |
| U-VP-2 | 多页白板上的「适配」与 100%（GPU 读回） | `cargo run --example fill_repro -- deck`：隐藏窗口的根视图是真实 `BoardView`，`BOUNDLESS_HOME` 指向一次性目录，聊天面板停靠，白板是合成的三页演示稿（每页中心一个品红块，起初只看到第一页的角落、块不在视口内）。按缩放栏按钮所在的位置真的点击：适配 → 翻到下一页 → 双击百分比 → 再适配 → 开目录面板 → 关目录面板 → 换到一块空白的白板后适配 | 适配后当前页的块居中在 (540, 465)、大小 56×36px（页面完整落在工具栏和底栏之间，缩放约 46%）；翻页后下一页同样；100% 后块 120×80px 仍居中；目录面板打开时自动重新适配到 (658, 465)，关闭后回到 (540, 465)；空白的白板上适配后相机回到 (0, 0, 100%)。共 6 项。退出码 0。反向对照（2026-12-16）：换回修复前的 `board.rs`，6 项里挂 4 项——适配把三页的块摊成一排、可视区变化后重新适配的还是全部页面、空白的白板不动 | P1 | ✅（2026-12-16） |
| U-RD-007 | 虚线样式 | dashed 矩形轮廓 | 路径段数显著多于实线（dash 切分） | P2 | 🆕 |
| U-RD-008 | 缩放稳定性 | 同一元素 zoom 0.5/1/2 各 paint | 路径数恒定（几何世界坐标缓存）；屏幕坐标随 zoom 缩放 | P1 | 🆕 |
| U-RD-009 | 退化输入 | 零宽/负尺寸/单点/空 points | 返回 `Empty` 或 dot，不 panic | P0 | ✅（2026-09-06；单点线=圆点按设计） |
| U-RD-010 | 图片资产名进指纹 | 同 seed 同 bounds 换 asset 名 | 指纹必变 | P0 | ✅（`image_elements_have_no_vector_geometry`） |
| U-RD-011 | 缓存指纹参数化矩阵 | 对 style 每个字段（含 dry_density/dry_width/line_type/opacity/text_align…）逐字段翻转 | 每次翻转指纹必变（参数化遍历，防新增字段漏哈希） | P0 | ✅（2026-09-06；**当场抓到 shadow 漏哈希真 bug**，见测试日志） |
| U-RD-012 | 几何生成性能预算 | 1000 个混合元素 `world_geometry` | 总耗时 < 预算（如 2s，release）；缓存二次构建 0 生成 | P2 | 🆕（`#[ignore]` 基准） |

#### 4.1.2 场景与画板核心（SC/BR）

| ID | 用例 | 操作 | 断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| U-SC-001 | Image 元素 serde 往返 | `ElementKind::Image{asset}` → JSON → 反序列化 | 字段无损；旧文件（无 image）照常加载 | P0 | 🆕 |
| U-SC-002 | 图片命中测试 | bounds 内/外/边缘 tol | 内外命中正确 | P0 | 🆕 |
| U-SC-003 | 命中测试矩阵 | 9 种 ElementKind × 内部/边缘/外部 | 全部按各自几何规则 | P1 | 部分✅（rect/ellipse/line 有） |
| U-SC-004 | elements_in / content_bounds | 混合元素集合 | 返回与 bounds 相交全集并集正确 | P1 | 🆕 |
| U-BR-001 | apply_style_to_selection | 多选混合样式 → 设 fill_style | 整组一致变更；`selection_fill_style` 返回 Some(同值)；不一致时返回 None 回退预设 | P0 | 🆕 |
| U-BR-002 | 渐变按钮缺省底色 | 无 background 选中矩形 → 点「渐」 | `background == Some(0xa5d8ff)` 且 fill_style = Gradient（回归 781ec73 前行为） | P0 | ✅（2026-09-06，`apply_fill_style` 纯函数） |
| U-BR-003 | insert 尺寸计算 | 各尺寸图片 × 各视口 | fit ≤ 视口 45%、不放大、居中、比例保持 | P0 | ✅（2026-09-06，`fit_image` 纯函数） |
| U-BR-004 | page_of_op | 每种 CanvasOp → 所属页 | 位置落在哪页返回哪页；UpdateElement 移动后跟随新页 | P1 | 🆕 |
| U-BR-005 | visible_world_bounds | 给定 camera/bounds | 世界可视矩形正确（含缩放/平移） | P1 | 🆕 |
| U-BR-006 | 自动保存节拍 | autosave_tick 模拟脏/干净 | 脏→写盘并清除脏标；干净→不写 | P1 | 🆕 |
| U-BR-007 | 删除级联 | 删容器形状 | 绑定标签随之删除 | P0 | 🆕 |
| U-BR-008 | 演示模式状态机 | start→翻页→idle 2.5s→chrome 隐藏→exit | 状态迁移与指针时间戳逻辑正确 | P2 | 🆕 |
| U-BR-009 | 工具栏收纳 | `toolbar_layout`：工具栏 18 个按钮、3 道分隔线，可用宽度 770 / 684 / 60 px | 770：全部在工具栏上（宽 763px）；684（1280 宽的窗口开着两侧面板）：保留前 14 个，其余进「更多」，两侧各留出空隙；60：只留「更多」 | P1 | ✅（2026-12-11） |

#### 4.1.3 AI（AI）

| ID | 用例 | 操作 | 断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| U-AI-001 | CanvasStyle 全字段 merge_into | 带/不带各字段叠加到 base | 提供字段覆盖、缺省字段继承 | P0 | 🆕（现散在 tools 校验里） |
| U-AI-002 | dry_density/dry_width 越界拒绝 | 0.04 / 0.96 / 0.19 / 2.1 | validate 报范围错误；边界值 0.05/0.95/0.2/2.0 通过 | P0 | ✅（本轮加入，需保持） |
| U-AI-003 | AddImage 参数校验 | width 19/20/4000/4001 | 两侧边界行为正确 | P0 | 🆕 |
| U-AI-004 | AddImage serde 往返 | 最小/全字段 JSON | path 必填，x/y/width 可选 | P0 | 🆕 |
| U-AI-005 | smooth 透传 | draw_polygon smooth=true | op 携带 smooth（回归：曾被硬编码 false） | P0 | ✅（随本轮语义，建议加显式断言） |
| U-AI-006 | 工具清单快照 | `tools()` 返回的 NAME 集合 | 与文档清单一致（防工具漏注册/误删） | P1 | 🆕 |
| U-AI-007 | 系统提示词快照 | agent system prompt | 含每个工具名 + fill_style 五种枚举 + dry_* 说明（内容变更需显式更新快照） | P2 | 🆕 |
| U-AI-008 | 会话 JSONL 损坏容忍 | 截断/脏行文件 load | 跳过坏行不 panic | P1 | 🆕 |

#### 4.1.4 文本/平台/更新器（TX/PF/UP）

| ID | 用例 | 操作 | 断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| U-TX-001 | wrap_width 折行 | 长段落 + 窄宽 | 行数、末行不溢出（配合 `measure_text` 纯函数路径） | P1 | 🆕 |
| U-TX-002 | 对齐偏移 | line_offsets × {Left,Center,Right} | 偏移方向与宽度关系正确 | P2 | 🆕 |
| U-PF-001 | 光标样式映射 | tool/modifier → cursor | 每种组合映射唯一且合理 | P2 | 🆕 |
| U-UP-001 | 更新清单下载解析（已有 3 个） | — | 保持 | P2 | ✅ |

### 4.2 L2 集成测试（新建 `tests/integration.rs`）

载体原则：不启动 GPUI 循环，组合多个真实模块；涉及 `BoardView` 的逻辑先抽纯函数再进 L1。

| ID | 用例 | 操作 | 断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| I-SC-001 | 场景文件兼容矩阵 | `tests/fixtures/` 下存放：v0.2 旧板、无 pages 板、无 line_type 板、含 image 板 | 全部可加载 → 再保存 → 再加载，语义等价（现有两个 ✅ 的扩展） | P0 | ✅（2026-09-06，JSON 内联于 `tests/integration.rs`） |
| I-SC-002 | CanvasOp 批量回放→场景 | eval `replay()` 结果与手工构造元素集合对比（类型/位置/样式） | 两轨一致（防 op 与手画行为漂移） | P1 | 🆕 |
| I-WK-001 | 图片资源存储往返 | `store_image_asset` → 磁盘 → `load_image_asset` 解码 | 尺寸/像素一致；重名自动避让（uuid）；目录自动创建 | P0 | ✅（2026-09-06，`src/assets.rs::AssetStore` 单元测试） |
| I-WK-002 | 工作区全生命周期 | create_board → scan → rename → delete → last_board 记取/恢复 | 每步磁盘状态与 API 返回一致（扩展现有 4 个） | P1 | 🆕 |
| I-HI-001 | 历史×场景组合 | 连续 20 次混合变更（增/删/改/层序）后逐步 undo 到空、redo 到顶 | 每步场景与录制快照一致 | P1 | ✅（2026-09-06，6 类混合变更逐步校验） |
| I-AI-001 | 会话绑定板切换 | session 绑定 board A/B → 切换 → 打开 | `open_session` 语义正确（现有 rebind 测试的端到端扩展） | P2 | 🆕 |
| I-TX-001 | 编辑会话×元素落盘 | 文本编辑会话 → commit → 场景序列化 → 重载 | 文本与 UTF-16 映射无损 | P1 | 🆕 |
| I-UP-001 | 原地更新残留清理 | 模拟 `.old` 残留 → `cleanup_old` | 清理且不动现役文件 | P2 | 🆕 |

### 4.3 L3 渲染断言细则

原则：**不渲染像素**，断言 `ReadyPath`/`WorldGeom` 的可观测属性（都是纯数据）。

- 几何属性：路径数量、包围盒（含 stroke 半宽外扩）、顶点密度随 zoom 的容差变化。
- 颜色属性：`ReadyPath.color` 为 `Background::Solid|Gradient`；渐变断言色标（角度、两端颜色、不透明度）。
- 确定性：同 seed 两次生成逐顶点相等；不同 seed 至少一顶点不同。
- 性能预算见 U-RD-012（`cargo test --release -- --ignored` 跑）。

### 4.4 L4 UI E2E（macOS，`scripts/e2e/`）

工具链（全部已在项目实践中验证）：

- 进程：`nohup target/release/boundless &`，`pgrep -x boundless` 守护；退出码即冒烟结果。
- 截图：`screencapture -x`（retina 2x）→ PIL 裁剪/降采样；亮度阈值：墨迹 <130、描边框 200~228、白底 ≥242。
- 点击：CGEvent 合成，**down→up 间隔 ≥60-80ms**（瞬时事件会被 GPUI 丢弃）；悬停高亮出现可验证事件到达。
- 键盘：CGEvent 键盘事件（Esc=53、F5=96、Z=6）；⚠️ 合成鼠标事件后 System Events 的 keystroke 会被吞。
- 前置：屏幕最好解锁（黑帧时 `shot()` 会自动 `caffeinate -u` 唤醒重拍）；测试用独立 `BOUNDLESS_HOME` 隔离用户工作区（✅ 2026-09-06 已实现，`src/ai/store.rs::data_dir()`，见路线图 R3 完成项）。

| ID | 场景 | 步骤（脚本化） | 像素/状态断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| E2E-001 | 启动冒烟 | 启动 → 等窗口 → 全屏截图 | 工具栏像素区非纯白；日志无 panic | P0 | ✅（2026-09-06；断言=自动定位到 17 个图标簇 + 无 panic） |
| E2E-002 | 画矩形 | 选矩形工具 → 按下拖动抬起 | 区域内出现墨迹行（亮度 <130 的行数 >0）；选中框出现 | P0 | ✅（2026-09-06；实跑 397-480 行） |
| E2E-003 | 五种填充切换 | 画圆 → 依次点 纹/密/实/彩/渐 → 每次截图 | 渐变模式：上 1/3 行均亮度 > 下 1/3（顶亮底暗）且列方向无此梯度；实心：填充区非白像素占比 > 纹 | P0 | 🆕（真·渐变回归主用例） |
| E2E-004 | 三种笔刷 | 画三笔：钢笔/铅笔/飞白 | 飞白笔迹的行覆盖率显著低于钢笔（断续） | P1 | 🆕 |
| E2E-005 | 图片粘贴 | 剪贴板放 PNG → Cmd-V | 视口中央出现非画布内容的大块异色区域；`.boundless/assets/` 新增 1 文件 | P0 | 🆕 |
| E2E-006 | 图片选择/缩放/删除 | 点击图片 → 拖角柄 → Delete | 尺寸变化（非白 bbox 变大）；删除后区域回到纯底 | P1 | 🆕 |
| E2E-007 | 选择/移动/撤销 | 画矩形 → 选择拖动 → Cmd-Z | 移动前后 bbox 变化；撤销后 bbox 还原且截图差 ≈0 | P0 | ✅（2026-09-06；**当场抓到 macOS Cmd-Z 无绑定的真 bug** 并修复，见测试日志） |
| E2E-008 | 文本编辑 | T → 点画布 → 输入 → Esc | 出现文字墨迹；Esc 后进入选中 | P1 | 🆕 |
| E2E-009 | 页面与演示 | F5 → 翻页 → Esc | F5 后 chrome 淡出（工具栏区像素变化）、翻页内容切换 | P1 | 🆕 |
| E2E-010 | 保存恢复 | 画 3 元素 → Cmd-S → 杀进程 → 重启 | 重启后元素数一致（读板文件 + 截图） | P0 | 🆕 |
| E2E-011 | AI 面板冒烟 | Ctrl-B 打开面板（不调用模型） | 面板区出现；输入框聚焦时单键工具快捷键不触发（`!Input` 上下文） | P1 | 🆕 |
| E2E-012 | 退出写盘 | 画未存内容 → 点红点退出 | 退出后板文件更新（autosave flush） | P1 | 🆕 |

运行方式：`python3 scripts/e2e/scenarios.py [e2e-001 …]`（不带参数则跑已实现的全部场景，当前为 001/002/007）；`scenarios.py calibrate` 打印自动定位到的工具栏按钮坐标。失败时截图自动留存 `/tmp/e2e-artifacts/<id>/`（全图+裁剪+diff）。

### 4.4b L4 界面驱动（全平台，`scripts/driver/`）

gpui-kit 1.0 的驱动可以在运行中的调试版应用里模拟点击、输入和滚动，并按 id 或标签查询元素，不移动系统鼠标。入口是 `Cargo.toml` 的可选特性 `driver`：开启后主窗口经 `gpui_kit::open_window` 打开并登记到驱动，正式构建不受影响。

- **推荐的入口是运行器**：`powershell -File scripts/driver/run.ps1 smoke`（或 `explorer`、`chat`、`settings`）。它先构建带驱动的版本，启动前校验 `target/debug/boundless.exe` 里确实有驱动代码，再隐藏运行、超时强杀。必须这么做的原因：`cargo test` 和 `cargo run --example` 会把普通构建重新链接到同一个 `target/debug/boundless.exe`，而普通构建不认隐藏开关、不读脚本、也不会自行退出——2026-12-15 直接启动它，在桌面上留了一个应用窗口。运行器的临时目录里还会放好一份连不上的 `config.json`。
- 运行：`GPUI_KIT_DRIVER=stdin cargo run --features driver < scripts/driver/smoke.txt`。脚本一行一条命令，每条回一行 JSON；任意一条出错，应用以退出码 1 结束。
- 传输方式（`GPUI_KIT_DRIVER`）：`stdin` 读完脚本就退出；`socket:<path>` 在 macOS/Linux 是 Unix 域套接字，在 Windows 上是仅当前用户可打开的命名管道 `\\.\pipe\<path>`（gpui-kit 1.1 起；`path` 只是名字，不创建文件）。socket 方式常驻到 `quit`，一次只服务一个连接，所以能分批发命令。
- **边看边试用 `pipe.ps1`**：`powershell -File scripts/driver/pipe.ps1 start` 让隐藏窗口常驻，之后 `send "click id:白板" "wait 300" "screenshot C:/Temp/a.png"` 每次发一批（界面状态在批次之间保留），`send -Script <文件>` 发整个脚本文件，`status` 查看会话，`stop` 结束。命令里的双引号过不了 `powershell -File`，带引号的命令放进脚本文件。保护措施和 `run.ps1` 相同（构建校验、沙箱 `config.json`、隐藏窗口，都在 `common.ps1`），另外 `-MaxMinutes` 到点（默认 30 分钟）由看门狗结束应用——会话期间应用占着 `target/debug/boundless.exe`，`cargo test` / `cargo run` 链接不了它，要先 `stop` 再构建。
- `screenshot <路径.png>` 在 Windows 上可用（2026-12-15 实测，1440×900）：上游文档说 Windows 没有无头渲染器，但带测试支持的 D3D11 渲染器实现了读回。它截的是应用自己的帧，不含桌面上的其他窗口。
- 元素要先登记才能被 `find` 或 `click id:…` 找到：组件库的控件自动登记，手写元素要加 `.id(..).test_support()`（`gpui_base::TestSupportExt`）。
- 冒烟脚本会开关目录面板并重新适配画布，`explorer.txt` 还会在工作区里新建文件夹和白板，所以都要加 `BOUNDLESS_HOME=<空临时目录>`，不碰自己的工作区。
- 加 `BOUNDLESS_DRIVER_HIDDEN=1` 让主窗口隐藏打开（仅 `driver` 构建有此开关）：驱动在进程内派发事件、直接读回帧，窗口不出现在桌面上，也不抢焦点，有人在用电脑时也能跑。2026-12-15 实测隐藏窗口下点击、输入、滚动、截图全部可用。
- 驱动的 `move` 把指针移到元素上，配合 `wait` 和 `screenshot` 可以检查悬停提示和悬停才出现的按钮。
- `scroll <目标> dx dy [lines]` 的 dy 为正是向上滚（内容下移），为负向下，和 GPUI 的约定一致；滚轮格式用 `lines` 单位。滚动当帧生效，紧跟的 `find` 就是滚动后的元素表。
- 第一次 `cargo run --features driver` 会按带测试支持的配置重编 gpui，约 4 分钟。
- **`BOUNDLESS_HOME` 隔离不了模型凭据。** 应用首次运行时若发现新目录里没有 `config.json`，会把旧配置目录的那份整个拷过来（`src/ai/store.rs` 的一次性迁移），API Key 也在里面。所以在空目录里发消息就是真实的模型调用。要发消息的脚本（`chat.txt`、`settings.txt`）启动前先在该目录放一份连不上的 `config.json`（见脚本开头）。
- 驱动找得到按钮和切换项，但找不到组件库的输入框（`Input` / `Textarea` 不登记，只有外层的 `InputGroup` 登记），也找不到 `Alert` 本身——只能按坐标点输入框，按关闭按钮 `label:"Close"` 找提示条。

| ID | 场景 | 步骤（脚本化） | 断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| U-DRV-1 | 驱动冒烟 | `scripts/driver/smoke.txt`：列窗口 → 找按钮 → 点「白板」→ 找到目录面板 → 点「适配」→ 读缩放比例 → 缩到 800×700 → 点「更多」→ 找到弹出菜单里的「保存」行 → 复原并退出 | 每条命令返回 `"ok":true`，退出码 0 | P1 | ✅（2026-12-15，Windows；18 条命令全部通过） |
| U-DRV-2 | 目录树 | `scripts/driver/explorer.txt`：新建文件夹和白板 → 悬停文件夹行点「＋」→ 点文件夹展开 → 点其中的白板展开会话 → 找到并点开「新对话」→ 点「✎」改名并回车 → 点改名后的文件夹 | 每条命令返回 `"ok":true`，退出码 0（树只提供它画出来的行，上一步没生效时下一步的 `click` 就会失败） | P1 | ✅（2026-12-15，Windows，隐藏窗口；32 条命令全部通过） |
| U-DRV-3 | 悬停提示 | 驱动脚本：`move id:"撤销"` → 等 1.5 秒 → `screenshot`；对「保存」重复 | 截图里提示为「撤销 Ctrl+Z」「保存 Ctrl+S」——角标取自真实按键绑定，Cmd 系绑定只在 macOS 注册 | P2 | ✅（2026-12-15，Windows；一次性脚本，未入库） |
| U-DRV-4 | 样式栏与右键菜单 | 驱动脚本：选「矩形」→ 样式栏出现切换组 → 悬停「实」出现「实心填充」→ 点「彩」选中态转移 → 拖出矩形后右键 → 菜单项带快捷键角标，层级操作按能否移动灰显 → Esc 关闭后按 `r` 仍能切换工具 → 点空白处关闭 → 「删除」生效并关闭 → 「帮助 → 关于」是描述列表 | 截图核对；关闭后 `find role:menuitem` 为 0 | P1 | ✅（2026-12-15，Windows，隐藏窗口；一次性脚本，未入库） |
| U-DRV-5 | 标题栏按钮与双击 | 驱动脚本：点 `win-max` → 再点 → 标题栏空白处双击两次 | `windows` 回包的尺寸在 1440×900 与最大化之间往返 | P1 | ✅（2026-12-15，Windows，可见窗口；一次性脚本，未入库） |
| U-DRV-6 | 拖动标题栏移动窗口 | 手动：按住标题栏空白处拖动；点菜单、点设置和窗口按钮不应开始拖动 | 窗口跟随指针；按钮各司其职 | P1 | ⬜ 待手动（驱动的拖动是进程内事件，走不到系统层面） |
| U-DRV-7 | 聊天面板 | `scripts/driver/chat.txt`：悬浮条上点推理强度 → 弹出层里有低/中/高 → 点「高」→ 触发按钮标签变「高」→ 展开对话面板 → 找到「高」（选中）、「收起」、「新建」、模型标签 → 点输入框、输入、回车 → 找到错误条的关闭按钮并点掉 | 每条命令返回 `"ok":true`，退出码 0；展开后 `find label:"高"` 的回包里 `checked` 为真 | P1 | ✅（2026-12-15，Windows，隐藏窗口；24 条命令全部通过） |
| U-DRV-8 | 设置页 | `scripts/driver/settings.txt`：打开设置 → 外观页有「跟随系统」→ 点「深色」→「深色」选中 → 点「浅色」→「浅色」选中 → 进「AI 模型」→ 找到并点「保存」→ 再找到 → 进「工作区」→ 找到「更改目录…」和「恢复默认位置」→ 关闭 | 每条命令返回 `"ok":true`，退出码 0 | P2 | ✅（2026-12-15，Windows，隐藏窗口；25 条命令全部通过） |
| U-DRV-9 | 管道会话 | `pipe.ps1 start` → `send` 调整窗口并点「白板」→ 另一次 `send` 找目录面板、点「适配」、截图 → `send` 里夹一条不存在的 id → 再 `send` 查按钮 → 运行中再 `start` → `send -Script` 点「白板」收起面板 → `stop`。另起 `-MaxMinutes 1` 的会话放着不管；从外部结束应用后再 `send` | `start` 的 `windows` 回包 `visible:false`；第二次 `send` 里目录面板仍在（状态保留）；坏命令那条回 `"ok":false`、`send` 退出码 1，之后的 `send` 照常；运行中 `start` 退出码 2；`stop` 退出码 0，无残留进程和状态文件；到点后应用被结束、状态文件被清掉；应用被外部结束后 `send` 退出码 1 并收尾 | P2 | ✅（2026-12-23，Windows，隐藏窗口；升 gpui-kit 1.1.0 时实测） |

2026-12-23 升到 gpui-kit 1.1.0 后，U-DRV-1、2、7、8 的入库脚本复跑通过（18 / 32 / 24 / 25 条命令）。

### 4.5 L5 AI Agent 评测

| ID | 用例 | 载体 | 断言 | 优先级 | 状态 |
|---|---|---|---|---|---|
| AI-EV-001 | 既有 rubric 回归 | `cargo test -p boundless eval`（29 个 ✅） | 保持通过 | P0 | ✅ |
| AI-EV-002 | 录制回放金样 | 把历史会话的 op 序列存 `tests/fixtures/ops/*.json`，逐个 replay + rubric | 评分不低于基线（防提示词/布局回归）。⚠️ 2026-09-06 修复 push_shape 漏计 ops_applied 后，依赖该计数的评分阈值整体上移，录制金样时需重新校准基线 | P1 | 🆕 |
| AI-EV-003 | 工具 schema 快照 | 序列化全部 `ToolDefinition` | JSON Schema 与快照 diff（防字段漂移破坏模型端契约） | P1 | 🆕 |
| AI-EV-004 | 真实模型端到端 | 手动/夜间：3 个标准任务（登录流程图/水墨山水/思维导图）跑真模型 → rubric 评分 | 评分达标；成本记录在案 | P2 | 🆕 |

---

## 5. 横切：静态检查、覆盖率、性能

| 项 | 工具 | 门禁 |
|---|---|---|
| 格式 | `cargo fmt --check` | 提交前 + CI |
| Lint | `cargo clippy --all-targets -- -D warnings` | CI（先清零现有警告） |
| 覆盖率 | `cargo llvm-cov --html`（本地）/ CI 上报数值 | L1+L2 行覆盖 ≥60% 起步，目标 75% |
| 测试隔离 | 单测禁止写真实 `~/.boundless`；一律临时目录（`workspace.rs` 现有测试已是范式） | code review 检查项 |
| 性能基准 | `#[ignore]` 预算测试（U-RD-012）+ 可选 criterion：fingerprint、geometry、layout | 夜间跑，超预算 20% 告警 |

## 6. CI 集成（改造 `.github/workflows/ci.yml`）

1. **保留** Windows `cargo test` 作业（现状）。
2. **新增** macOS 作业：`macos-latest`，`cargo fmt --check && cargo clippy -D warnings && cargo test`（L1-L3；macOS 是主开发平台，必须与 Windows 同绿）。
3. PR 触发全部；main 触发全部 + 覆盖率数值上报；nightly（cron）跑 L2 全量 + L3 预算 + `AI-EV-002` 录制回放。
4. L4 E2E 不进 CI（需要解锁的 GUI 会话），作为**发版前本地门禁**：`scripts/e2e/scenarios.py` 全绿才允许打 tag（可写进 `package-macos.sh` 前置提示）。

## 7. 落地路线图

| 阶段 | 内容 | 交付物 | 预估 |
|---|---|---|---|
| R1（立即） | U-RD-002/009/011、U-BR-001/002/003、U-AI-002/003/005、I-WK-001、E2E-001/002/007 | 本轮三特性（渐变/图片/飞白）的回归网 | 1~2 天 | ✅（2026-09-06 全部完成） |
| R2（本迭代） | L2 `tests/` 骨架 + fixtures 兼容矩阵、CI macOS 作业、clippy 清零、覆盖率基线 | `tests/integration.rs`、ci.yml v2 | 2~3 天 | 部分完成（tests/ ✅） |
| R3（下迭代） | E2E 全套 + `BOUNDLESS_HOME` 隔离支持、历史/自动保存抽纯函数进 L1 | `scripts/e2e/scenarios.py` 全套 | 3~5 天 | **BOUNDLESS_HOME 已落地（2026-09-06）**；E2E 剩余用例继续 |
| R4（持续） | AI 录制回放金样、性能预算、真实模型夜间评测 | nightly 工作流 | 持续 |

## 8. 已知不可自动化项（明确不做）

- 真实 Apple Pencil/触控笔压手感（硬件在环）——以 `ink/` 单元测试模拟信号替代。
- `PathBuilder::fill()` 的渲染产物（Windows 最小复现工程与 macOS 真机截图均证实不可见，全 App 一律用排线兜底）——以 L3 几何断言 + macOS E2E 覆盖语义。
- 视觉美感（渐变色标是否"好看"）——rubric 只管结构，美感人工评审。
- 锁屏/多显示器切换等系统级行为。

## 附录 A：E2E 工具链速查（来自项目实践）

| 需求 | 方法 |
|---|---|
| 启动 | `nohup target/release/boundless > /tmp/boundless.log 2>&1 &` |
| 截图 | `screencapture -x /tmp/x.png`（2880×1800 retina） |
| 点击 | CGEvent down→up ≥60-80ms（`scripts/e2e/kit.py` 已封装） |
| 按键 | `osascript -e 'tell application "System Events" to key code 53'`（Esc=53、F5=96） |
| 剪贴板 | `osascript -e 'set the clipboard to (read (POSIX file "/tmp/x.png") as «class PNGf»)'` |
| 板文件 | `~/.boundless/workspace/*.boundless`（JSON）；`app.json` 的 `last_board` 仅在应用退出期间可改 |
