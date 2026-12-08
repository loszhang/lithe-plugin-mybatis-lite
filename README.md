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

插件 ID：`io.github.lithe-idea.mybatis-lite`。需要支持插件契约 v0 的新版 Lithe 桌面端
（`desktop-v*` 预发布版）。

- **直接装 zip**（已实测）：在 Lithe 的插件页选择从文件安装，选中
  `dist/<version>/mybatis-lite-<version>-windows-x64.zip`，确认权限弹窗后启用。
  **重装必须先卸载旧版本**：宿主拒绝同版本重复安装（报 `plugin package is already installed`）。
  另需先关闭并重启 Lithe，否则旧的 backend 进程仍占用插件目录。
- 也可以走插件源：把 zip 发到 GitHub Release，用 `scripts/make-index.ps1 -RepoUrl <仓库 URL>`
  生成 `lithe-plugin-index.json` 放到仓库根，再在「设置 → 插件 → 插件市场 → 插件仓库」里添加该仓库 URL。

打包命令：`pwsh -File scripts/package.ps1`。升级时递增 `plugin.json` 的 `version` 后重新打包安装。

## 使用

1. 用 Lithe **打开 Java 项目所在的文件夹**（必须是 workspace，单独打开文件不触发激活）。
2. Mapper 接口 `.java`：在**抽象方法所在行左侧 gutter** 看到链接图标，提示文字
   `MyBatis → <statement id>`（例如 `MyBatis → selectById`），点击跳到对应 XML statement。
3. Mapper `.xml`：在 `<select|insert|update|delete id="...">` 所在行左侧看到
   `MyBatis → <接口名>.<方法名>`，点击跳回 Java 方法。
4. 目标文件未打开时会自动打开并定位到对应行。

**索引时机**：首次在 `.java`/`.xml` 里触发箭头收集时，backend 扫描工作区所有 `.java`/`.xml`
建立配对缓存。之后新增/改名 mapper 文件，需要**切换一次标签页**重新触发收集才会刷新缓存。

箭头不出现时按这个顺序排查：

| 检查项 | 说明 |
| --- | --- |
| 是否打开了文件夹 | 单文件不激活插件 |
| 文件扩展名 | 只处理 `.java` / `.xml` |
| XML 结构 | 必须是 `<mapper namespace="...">` + `<select\|insert\|update\|delete id="...">` |
| Java 侧 | 必须是接口里的抽象方法；同名重载只索引第一个 |
| 索引路径 | 只索引本地工作区，远程工作区不支持 |
| 宿主版本 | 旧版 Lithe 不提供 `editor/registerActions`，会忽略箭头 |

装好后仍无箭头，先看宿主日志里的 collect 结果：

```
%LOCALAPPDATA%\Lithe Desktop\logs\sessions\<最新会话>\plugins\io.github.lithe-idea.mybatis-lite\host.log
```

`operation=mybatisLite.collect` 出现 `code=internal_error` 说明后端抛错（0.1.1 及更早版本
曾因 `workspace/findFiles` 没带 workspace context 直接失败）；没有这条记录说明 collect 没被调用，
问题在注册或选择器。

## 已知限制

- 索引按工作区根目录缓存：新增 mapper 文件后需要切换一次标签页触发 collect 才会重新定位
- 同名重载方法只保留第一个（与官方 mybatis.rs 一致）
- `.jsp` 内的 SQL 不处理
- 宿主需支持 `editor/registerActions`；旧版 Lithe 会直接忽略本插件的 gutter 箭头

## 许可

Apache-2.0。索引算法移植自 Lithe 官方插件（Apache-2.0）。
