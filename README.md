# AnyTools

本地优先的文档工具箱（原 AnyOCR）。核心逻辑用 Rust 编写，桌面端为 Tauri 2 + Vue 3，同时提供命令行和 MCP 服务。

- **图片识别**：截图、粘贴、批量图片、二维码读写。用 Tauri 重写 [Umi-OCR](https://github.com/hiroi-sora/Umi-OCR)，并增加在线 OCR 引擎（PaddleOCR、MinerU 等）。
- **文档识别**：参考 OCRmyPDF，为扫描版 PDF 添加不可见文字层，使其支持搜索和复制，原图像不重新压缩。
  - 可选识别数学公式：复制、导出文本和文字层里的公式都是 LaTeX，行内写成 `$…$`，独立写成 `$$…$$`。公式位置由本地 PP-DocLayoutV3 找出，内容用本地 PP-FormulaNet（离线）或“AI 服务”里的视觉大模型识别（快约 5 倍，会上传公式截图）。
  - 转 Markdown 依次尝试 MinerU、PaddleOCR-VL（排队已满时改用 PP-StructureV3）、本地识别（文字 + 公式），没有 Token 或请求失败时自动换下一个。
- **文档翻译**：保留版面、公式和图表，输出单语 PDF 与双语对照 PDF（左右并排或交替页），翻译 PDF 时不改动原来的排版和公式。
  - 版面分析使用 PP-DocLayoutV3。
  - 公式按字形保护，原样搬到译文中的新位置。
  - 支持术语表与自动术语提取、翻译缓存。
  - 扫描件可先 OCR 再翻译。
  - 一篇 28 页的论文约 15 秒译完（DeepSeek）。
- **AI 服务**：在一个界面里统一管理大模型服务商，包括厂商、聚合平台和本机的 Ollama / LM Studio。可从服务商获取模型列表，并自动识别视觉、推理能力；可测试延迟和看图能力；为翻译、术语提取、OCR 复核、视觉识别分别选择模型。
- **视觉大模型复核**：与 OCR 并行运行，对照图片只改错字，尽量不增加总用时。
- **给 AI 智能体用**：`anytools mcp` 提供 MCP 服务，并附带 Claude Code 插件与 Skill。Claude Code、Codex 等可以直接读取图片和扫描件。见 [docs/AGENTS-INTEGRATION.md](docs/AGENTS-INTEGRATION.md)：

  ```text
  /plugin install anytools --marketplace copylee711/anytools
  ```

## 命令行示例

```powershell
anytools ocr a.png
anytools pdf scan.pdf scan.ocr.pdf
anytools pdf --formula book.pdf                                 # 识别公式，文字层里是 LaTeX
anytools pdf --formula=llm book.pdf                             # 公式交给视觉大模型（默认 DeepSeek），快很多
anytools md book.pdf --pages 1-20                              # 转 Markdown：MinerU → PaddleOCR-VL → 本地识别
anytools translate paper.pdf --to zh-CN --service deepseek    # 输出 paper.zh-CN.mono.pdf / .dual.pdf
anytools translate flyer.pdf --ocr --dual-mode alternate       # 无文字层的页先 OCR
```

翻译所需的 API Key 用 `anytools auth set vlm_deepseek` 保存到系统凭据管理器，也可以用环境变量 `DEEPSEEK_API_KEY` 提供。

> 开发计划见 [docs/PLAN.md](docs/PLAN.md)，调研见 [docs/RESEARCH.md](docs/RESEARCH.md)。

## 致谢

- [Umi-OCR](https://github.com/hiroi-sora/Umi-OCR)（MIT）：功能设计与部分算法来源，详见 [NOTICE](NOTICE)。
- [OCRmyPDF](https://github.com/ocrmypdf/OCRmyPDF)：PDF 文字层方案参考。
- [PDFMathTranslate](https://github.com/PDFMathTranslate/PDFMathTranslate-next) / [BabelDOC](https://github.com/funstory-ai/BabelDOC)、[zotero-pdf2zh](https://github.com/guaguastandup/zotero-pdf2zh)：PDF 翻译的思路与功能参考（本项目为独立的 Rust 实现，未使用其代码）。
- [PaddleOCR](https://github.com/PaddlePaddle/PaddleOCR)、[oar-ocr](https://github.com/greatv/oar-ocr)、[pdfium-render](https://github.com/ajrcarey/pdfium-render)、[lopdf](https://github.com/J-F-Liu/lopdf)、[subsetter](https://github.com/typst/subsetter)、[models.dev](https://models.dev)。
