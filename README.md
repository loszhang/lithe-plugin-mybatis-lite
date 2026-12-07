# MyBatis Lite for Lithe

一个**不依赖 JDK / JDT LS / Maven / Gradle** 的轻量 MyBatis 插件，只做一件事：
在 Mapper 接口方法和 XML statement 之间提供 gutter 箭头互跳。

设计上复用了 Lithe 官方 `lithe-plugin-java` 的 MyBatis 索引算法
（`crates/java-domain/src/languages/mybatis.rs`，Apache-2.0），但把它从完整
Java Support 插件里独立出来，常驻内存只有几十 MiB。

## 能做什么 / 不能做什么

| 能力 | 支持 |
| --- | --- |
| Mapper 接口方法 ↔ XML `<select/insert/update/delete id>` 互跳 | ✅ |
| 跳进 JDK / Maven / Gradle 依赖 | ❌（交给 Java Support Lite） |
| 代码补全、hover、诊断、重构 | ❌ |
| `@Select` 等注解式 SQL | ❌（当前只索引 XML） |
| 远程工作区 | ❌（仅本地工作区） |

可以和 **Java Support Lite** 共存：本插件走 `editor/registerActions`（gutter 箭头），
不声明 `languageServers`，不占用「一门语言一个 language server」的名额。

## 原理

1. `onWorkspaceOpen` 后，backend 通过 `workspace/findFiles` 拿所有 `.java` / `.xml` 文件
2. 用 tree-sitter 解析 Java 接口的抽象方法，用正则解析 XML 的 `<mapper namespace>` +
   `<select|insert|update|delete id>`，按 namespace + 方法名配对
3. 通过 `editor/registerActions` 在两个方向的符号旁注册 gutter arrow
4. 点击箭头时 backend 返回 `reveal.locations`，宿主打开并定位到配对文件

索引只在 workspace 根目录变化时重建；编辑器里的未保存文本会用于重新定位箭头。

## 构建与测试

```bash
cargo test                       # 5 个测试：索引配对、注释忽略、未保存覆盖、UTF-16 定位、URI
cargo build --release            # 生成 target/release/lithe-plugin-mybatis-lite.exe
pwsh -File scripts/package.ps1   # 生成 dist/<version>/mybatis-lite-*.zip
```

Rust SDK 依赖 `Lithe-IDEA/Lithe-core-rust` 的 `main` 分支（Rust SDK 暂无发布 tag）。

## 安装

**Lithe 没有「从本地 zip 安装」按钮**，插件必须来自插件源（marketplace）。本插件尚未收录进官方
Lithe Store，所以要通过**自定义插件源**安装。插件 ID：`io.github.lithe-idea.mybatis-lite`。

前提：使用支持插件契约 v0 的新版 Lithe 桌面端（`desktop-v*` 预发布版）；旧版 0.x 读不了社区插件源。

1. **打包**：本地运行 `pwsh -File scripts/package.ps1`，生成
   `dist/0.1.0/mybatis-lite-0.1.0-windows-x64.zip`。
2. **建仓库**：在 GitHub 建一个**公开**仓库（例如 `lithe-plugin-mybatis-lite`），把项目文件推上去。
3. **发 Release**：在仓库创建**正式 Release**（不是 draft / pre-release），标签 `v0.1.0`，
   把上一步的 zip 作为资产上传。资产名必须保持 `mybatis-lite-0.1.0-windows-x64.zip`。
4. **生成索引**：运行
   `pwsh -File scripts/make-index.ps1 -RepoUrl https://github.com/<你的用户名>/lithe-plugin-mybatis-lite`，
   生成 `lithe-plugin-index.json`，提交到**仓库根目录**（文件名不能改）。
5. **在 Lithe 添加源**：设置 → 插件 → 插件市场 → 打开「插件仓库」设置（齿轮）→
   粘贴第 2 步的仓库 URL（`https://github.com/...`，不需要 index 直接链接）→ 添加 → 选中该源。
6. **安装**：在插件市场找到 **MyBatis Lite** → 安装 → 在权限确认弹窗里点确认 →
   到「已安装」页确保插件处于启用状态，必要时重启 Lithe。

以后升级：递增 `plugin.json` 的 `version`，重新打包、发新 Release、重跑 `make-index.ps1`，
Lithe 的插件页会出现更新。

> 手动把 zip 解压到 `%LOCALAPPDATA%\Lithe Desktop\plugins\<id>\<version>\` 也能让宿主识别到包，
> 但启用状态由应用设置管理，不保证自动启用；建议走上面的插件源流程。

## 已知限制

- 索引按工作区根目录缓存：新增 mapper 文件后需要切换一次标签页触发 collect 才会重新定位
- 同名重载方法只保留第一个（与官方 mybatis.rs 一致）
- `.jsp` 内的 SQL 不处理
- 宿主需支持 `editor/registerActions`；旧版 Lithe 会直接忽略本插件的 gutter 箭头

## 许可

Apache-2.0。索引算法移植自 Lithe 官方插件（Apache-2.0）。
