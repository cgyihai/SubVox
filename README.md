# SubVox / SUPes

SubVox 是跨平台的蓝光字幕处理工具，把 ASS/SSA/SRT 渲染、BDN+XML / SUP / PES+MUI 编码与转换整合在同一个程序中。

- **SubVox**：图形界面。直接内置渲染与编码核心，并自动加载随包附带的 VSFilterMod 插件。
- **SUPes**：统一命令行程序。既可执行原来的 SUPes 编码/转换语法，也可执行 `render-ass` 渲染语法。

## 发布包内容

| 文件 | 作用 |
|---|---|
| `subvox` / `subvox.exe` | 图形界面 |
| `supes` / `supes.exe` | 统一命令行 |
| `VSFilterMod.dll` / `vsfiltermod.so` / `vsfiltermod.dylib` | 随包附带的字幕渲染插件 |

请保持这些文件位于同一目录。用户不需要单独安装 VSFilterMod。

## CLI 示例

```sh
# ASS/SSA/SRT → BDN+XML（默认同时编码 SUP）
supes render-ass input.ass -o output/movie.xml

# BDN+XML → SUP + PES + MUI
supes -i movie.xml -o movie

# SUP → PES + MUI（原样转封装）
supes -i movie.sup -o movie --to pes

# 显式 encode 写法与省略 encode 的原 SUPes 写法等价
supes encode -i movie.xml -o movie
```

完整参数：

```sh
supes --help
supes render-ass --help
```

## 平台

GitHub Actions 会为 Windows x86_64、Linux x86_64/aarch64、macOS arm64/x86_64 构建发布包。渲染插件来自 [cgyihai/VSFilterMod](https://github.com/cgyihai/VSFilterMod)，在每个平台上同步编译并打包。

## 许可

GNU GPL v3 或更新版本。见 [LICENSE](LICENSE)。
