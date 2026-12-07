[English](README.md) · [Español](README.es.md) · 中文

# planeweaver-core

[Planeweaver](https://github.com/planeweaver-app/planeweaver-core) 的共享 Rust
核心：领域模型、绘制列表、wgpu 渲染器、本地存储和扩展边界。桌面客户端、服务端的
WebAssembly 客户端和移动端伴侣都构建在这些 crate 之上。

| Crate | 作用 |
|---|---|
| `planeweaver-core` | 地图文档、战争迷雾、投影、标记、时钟与合并规则。没有 UI、IO 或 GPU。 |
| `planeweaver-viewer` | 文档 + 相机 → 与后端无关的绘制列表 |
| `planeweaver-render` | 绘制列表的 wgpu 执行器 |
| `planeweaver-store` | 本地持久化：笔记、文档、按内容寻址的资源 |
| `planeweaver-legacy` | Dungeon Revealer Desktop 数据的单向导入 |
| `planeweaver-api` | 与服务端共享的版本化传输类型 |
| `planeweaver-backend-client` | 离线优先的同步引擎 |
| `planeweaver-extension-sdk` | WebAssembly 扩展的 guest SDK |
| `planeweaver-extension-api` | 宿主扩展 API |
| `planeweaver-extension-host` | 扩展加载器与监管器 |

包名是 `planeweaver-*`，库名是 `pw_*`，因此代码中写作 `pw_core`、`pw_viewer`。

## 构建

稳定版 Rust；可移植的 crate 不需要 GPU：

```sh
cargo test --workspace
cargo check -p planeweaver-core -p planeweaver-viewer \
    -p planeweaver-api -p planeweaver-extension-sdk --target wasm32-unknown-unknown
```

`planeweaver-render` 的 GPU 测试带有 `#[ignore]`，需要真实设备。

## 许可

除 `planeweaver-extension-sdk` 外均为 AGPL-3.0-or-later；该 SDK 使用
Apache-2.0，以免第三方扩展因为链接它而被迫进入 copyleft。见
[`docs/licensing.md`](docs/licensing.md)。

美术资源为 CC BY 4.0；名称与图标适用
[商标政策](https://github.com/planeweaver-app/.github/blob/main/TRADEMARK.md)。
