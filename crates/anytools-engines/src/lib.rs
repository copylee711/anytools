//! AnyTools 引擎实现。
//!
//! - [`local`]：本地离线 PP-OCR 引擎（oar-ocr + ONNX Runtime）。
//! - [`online`]：在线 OCR 服务（PaddleOCR、百度、腾讯、有道、Google、Azure、OCR.space、Mistral）与 MinerU 文档解析。
//! - [`layout`]：版面分析（PP-DocLayout）。
//! - [`formula`]：公式识别（版面分析找公式区域 + PP-FormulaNet 输出 LaTeX），以包装引擎的形式接入。
//! - [`chain`]：按优先级依次尝试的 fallback 链。
//! - [`credentials`]：凭据（系统凭据管理器 + 环境变量），桌面端与命令行共用。
//! - [`vlm`]：视觉大模型（OpenAI 兼容）：识别引擎与并行复核。

pub mod chain;
pub mod credentials;
pub mod formula;
pub mod layout;
pub mod llm;
pub mod local;
pub mod online;
pub mod vlm;

pub use chain::ChainEngine;
pub use formula::{FormulaEngine, FormulaModel};
pub use layout::LayoutModel;
pub use local::{Device, LocalConfig, LocalEngine, LocalModel};
