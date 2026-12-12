[English](README.md) · [Español](README.es.md) · 中文

# planeweaver-core

Planeweaver 里决定一场游戏*是什么*的那一部分。

一张桌子需要一份文档：地图、战争迷雾、标记、角色、笔记。它需要一条关于
谁能看见什么的规则，以及一个把这份文档变成画面的投影。这个仓库就是这三样
东西，别的一概没有——没有窗口，没有 I/O，没有 GPU，没有任何框架。

正是这一点让平台剩下的部分成为可能。桌面客户端把文档投影到第二块屏幕上；
浏览器客户端把它渲染到画布上；手机向它索取；服务器把它存起来。大家的
说法一致，是因为大家读的是同一个模型；而大家对迷雾没有分歧，是因为
迷雾的规则住在这里，而不是在每个客户端里各写一份。

![Planeweaver 平台：主持人的笔记本电脑、投影仪、每位玩家的手机和一场在线游戏，
全部架在同一个内核之上](docs/media/platform.png)

## 用平实的话讲这个模型

**文档就是那张桌子。** 一个 `MapDocument` 保存地图的尺寸和网格、迷雾、标记、
图层、角色和笔记，还有一个说明它处于什么状态的修订号。

**迷雾是一张网格，不是一张图片。** 每一格保存两个状态位——未修改、已揭露或
已遮盖——被碰过的格子保存一个索引，指向一张很小的时间戳表。4096×4096 的迷雾
探索了 25% 时占 12 MB；如果每格都存一个稠密时间戳，会占 112 MB，而把它们
存成一张映射则要 1.1 GB。迷雾是作为一张纹理画出来、再采样到地图上的，
所以它的开销不会随着已揭露面积的增长而增长。

![主持人的地图：整张地图，透过半透明迷雾看见](docs/media/dm-view.png)

**玩家的副本是一份已发布快照。** 主持人发布时，迷雾中已揭露的格子变成
每格一位，标记变成一个列表，两者都盖上发布当时的修订号。玩家视图只读这份
快照，不读别的。还没画完的笔触、正在拖动的标记，都不在里面。

![玩家的画面：已发布的快照，迷雾完全不透明，未探索的地图一片漆黑](docs/media/players-view.png)

**投影是一个纯函数。** 一份文档加一台相机，产出一份绘制列表：矩形、图像、
网格线、文字，以及一个迷雾项。这份列表不认识 wgpu、WebGPU 或 WebGL2，
所以同一个函数驱动着所有客户端。玩家能看见什么是在这里决定的——在
viewer 里决定一次，而不是在每个后端里各决定一次：一个后端不可能因为
忘了某条规则，就把玩家视图弄错。

**合并规则也在这里。** 迷雾是一个 CRDT：一个设备揭露、另一个设备遮盖的
格子，最终结果是已揭露，而且这个结果与顺序无关，因此两台各自离线改过同一场
游戏的设备会合并到同一个状态。时间戳是混合逻辑时钟，正是它让离线优先的
客户端无需服务器仲裁就能合并。

## 各个 crate

| Crate | 作用 |
|---|---|
| `planeweaver-core` | 地图文档、战争迷雾、投影、标记、时钟与合并规则。无 UI、无 I/O、无 GPU。 |
| `planeweaver-viewer` | 文档 + 相机 → 一份与后端无关的绘制列表 |
| `planeweaver-render` | 绘制列表的 wgpu 执行器 |
| `planeweaver-store` | 本地持久化：笔记、文档、按内容寻址的资源 |
| `planeweaver-legacy` | 把 Dungeon Revealer Desktop 的数据单向导入进来的工具 |
| `planeweaver-api` | 与服务器共用的、带版本的线上类型 |
| `planeweaver-backend-client` | 离线优先的同步引擎 |
| `planeweaver-extension-sdk` | WebAssembly 客体的 SDK |
| `planeweaver-extension-api` | 宿主侧的扩展 API |
| `planeweaver-extension-host` | 扩展的加载器与监督器 |

包名是 `planeweaver-*`；库名是 `pw_*`，所以这些 crate 的使用方式是
`pw_core`、`pw_viewer` 等等。

结构背后的决策，见
[`docs/architecture.md`](docs/architecture.md)。

## 构建

稳定版 Rust；可移植的 crate 不需要 GPU：

```sh
cargo test --workspace
cargo check -p planeweaver-core -p planeweaver-viewer \
    -p planeweaver-api -p planeweaver-extension-sdk --target wasm32-unknown-unknown
```

`planeweaver-render` 的 GPU 测试标了 `#[ignore]`；它们需要一块设备。

## 状态

这是一个仍在建设中的产品的内核。桌面客户端
（[`planeweaver-desktop`](https://github.com/planeweaver-app/planeweaver-desktop)）
今天就跑在它上面；浏览器客户端、手机伴侣和服务器还不存在。

## 许可

AGPL-3.0-or-later，但 `planeweaver-extension-sdk` 是 Apache-2.0，这样第三方
扩展不会因为链接它就被拖进 copyleft。见 [`docs/licensing.md`](docs/licensing.md)。

美术资源为 CC BY 4.0；名称与图标适用
[商标政策](https://github.com/planeweaver-app/.github/blob/main/TRADEMARK.md)。
图片中的战斗地图是 DiceGrimorium 的 *Spooky Mausoleum*，不适用本许可。

安全问题请通过 GitHub 的私密漏洞报告提交；见 [`SECURITY.md`](SECURITY.md)。
