//! 版面分析模型（PP-DocLayout），供公式识别与文档翻译共用。
//!
//! 默认 PP-DocLayoutV3（25 类，含行内公式 `inline_formula`、独立公式 `display_formula` 与阅读顺序）；
//! 可选更小的 PP-DocLayout-M / S。模型首次使用时由 oar-ocr 从 ModelScope 下载并校验。

use std::sync::Mutex;

use anytools_core::EngineError;
use image::RgbImage;
use oar_ocr::domain::tasks::layout_detection::LayoutDetectionConfig;
use oar_ocr::predictors::LayoutDetectionPredictor;

use crate::LocalConfig;

/// 可选的版面模型。
pub const MODELS: &[(&str, &str)] = &[
    ("pp-doclayoutv3", "pp-doclayoutv3.onnx"),
    ("pp-doclayout-m", "pp-doclayout-m.onnx"),
    ("pp-doclayout-s", "pp-doclayout-s.onnx"),
];

/// 版面检测器（线程安全，内部串行推理）。
pub struct LayoutModel {
    predictor: Mutex<LayoutDetectionPredictor>,
}

impl LayoutModel {
    /// `name` 见 [`MODELS`]；`local` 提供设备与线程设置。
    pub fn new(name: &str, local: &LocalConfig) -> Result<Self, EngineError> {
        let file = MODELS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, f)| *f)
            .ok_or_else(|| EngineError::Model(format!("未知的版面模型：{name}")))?;
        let path = oar_ocr::download::resolve_path(file)
            .map_err(|e| EngineError::Model(format!("版面模型下载失败：{e}")))?;
        let (preset, config) = match name {
            "pp-doclayoutv3" => (
                "pp_doclayoutv3",
                LayoutDetectionConfig::with_pp_doclayoutv3_defaults(),
            ),
            "pp-doclayout-m" => (
                "pp_doclayout_m",
                LayoutDetectionConfig::with_pp_structurev3_thresholds(),
            ),
            _ => (
                "pp_doclayout_s",
                LayoutDetectionConfig::with_pp_structurev3_thresholds(),
            ),
        };
        let mut builder = LayoutDetectionPredictor::builder()
            .model_name(preset)
            .with_config(config);
        if let Some(ort) = crate::local::session_config(local) {
            builder = builder.with_ort_config(ort);
        }
        let predictor = builder
            .build(path.as_path())
            .map_err(|e| EngineError::Model(format!("版面模型加载失败：{e}")))?;
        Ok(Self {
            predictor: Mutex::new(predictor),
        })
    }

    /// 检测一张页面图片，返回 (标签, 像素框 [x0,y0,x1,y1], 置信度)，按阅读顺序。
    pub fn detect(&self, img: &RgbImage) -> Result<Vec<(String, [f32; 4], f32)>, EngineError> {
        let p = self
            .predictor
            .lock()
            .map_err(|_| EngineError::Model("版面模型锁已损坏".into()))?;
        let r = p
            .predict(vec![img.clone()])
            .map_err(|e| EngineError::Model(format!("版面分析失败：{e}")))?;
        let mut out: Vec<(String, [f32; 4], f32)> = r
            .elements
            .into_iter()
            .next()
            .unwrap_or_default()
            .into_iter()
            .map(|e| {
                let xs = e.bbox.points.iter().map(|p| p.x);
                let ys = e.bbox.points.iter().map(|p| p.y);
                let b = [
                    xs.clone().fold(f32::MAX, f32::min),
                    ys.clone().fold(f32::MAX, f32::min),
                    xs.fold(f32::MIN, f32::max),
                    ys.fold(f32::MIN, f32::max),
                ];
                (e.element_type, b, e.score)
            })
            .collect();
        if !r.is_reading_order_sorted {
            // 没有阅读顺序时按“上到下、左到右”的粗略顺序
            out.sort_by(|a, b| {
                (a.1[1] / 20.0)
                    .floor()
                    .total_cmp(&(b.1[1] / 20.0).floor())
                    .then(a.1[0].total_cmp(&b.1[0]))
            });
        }
        Ok(out)
    }
}
