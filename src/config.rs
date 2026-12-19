//! 設定層。唯一參數真相來源，零業務邏輯。
//!
//! 本模組只定義 preset 數值表、CLI 覆寫合併與合法性檢查，不做檔案
//! 讀寫（序列化快照本身除外）、文字正規化、切片解析或流程調度。
//! 處理模組只收不可變子設定，預設常數不得散落回管線。
//!
//! 三檔以成品壓縮比為綱。素材必大於成品，不走膨脹：乾淨轉換率
//! 0.80–0.95（實測 r11 0.82、原神 0.95），引文與骨架比值約 0.42，
//! 成品約骨架 × (1 + 0.42) × 0.85 ≈ 骨架 × 1.207，骨架除數 =
//! 成品壓縮比 × 1.207。material_ratio 1.2 只作防灌水上限，不參與
//! 公式推導。

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// 官方三檔。精簡 150:1、預設 90:1、詳細 60:1。不設 40:1，
/// 需要時以個別參數 CLI 覆寫。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Preset {
    Compact,
    Default,
    Detailed,
}

impl Preset {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "compact" => Ok(Self::Compact),
            "default" => Ok(Self::Default),
            "detailed" => Ok(Self::Detailed),
            other => bail!("未知 preset {other}，可用 compact、default、detailed"),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Default => "default",
            Self::Detailed => "detailed",
        }
    }
}

/// L1 預算。骨架上限依批次字數比例浮動，公式值加容差帶，
/// 只在極短尾批設防呆底線，不用固定常數夾層。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct L1BudgetConfig {
    /// 成品壓縮比，原文漢字比摘要漢字。
    pub finished_ratio: f64,
    /// 骨架除數，批次漢字除以此值為骨架公式值。
    pub skeleton_divisor: f64,
    /// 母題、鏡像、回扣等敘述欄位除數。
    pub field_divisor: f64,
    /// 公式值容差帶比例，上限為公式值乘 1 加此值。
    pub limit_tolerance: f64,
    /// 極短尾批防呆底線，骨架與欄位上限不低於此值。
    pub limit_floor: usize,
    pub quotes_min: usize,
    pub quotes_max: usize,
    /// title、state 每項與 delta note 字數上限。
    pub short_field_max: usize,
    /// 孤立片段描述漢字下限與上限。
    pub fragment_min_hanzi: usize,
    pub fragment_max_hanzi: usize,
}

impl L1BudgetConfig {
    fn limit(&self, batch_hanzi: usize, divisor: f64) -> usize {
        let formula = batch_hanzi as f64 / divisor * (1.0 + self.limit_tolerance);
        (formula.ceil() as usize).max(self.limit_floor)
    }

    pub fn skeleton_limit(&self, batch_hanzi: usize) -> usize {
        self.limit(batch_hanzi, self.skeleton_divisor)
    }

    pub fn field_limit(&self, batch_hanzi: usize) -> usize {
        self.limit(batch_hanzi, self.field_divisor)
    }

    /// 推導素材壓縮比，骨架加引文。引文比值以實測 0.42 計。
    pub fn material_ratio_estimate(&self, quote_ratio: f64) -> f64 {
        self.skeleton_divisor / (1.0 + quote_ratio)
    }
}

/// rolling state 與記憶包。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateConfig {
    pub state_target_bytes: usize,
    pub state_hard_bytes: usize,
    pub memory_entity_limit: usize,
    pub memory_thread_limit: usize,
    pub dormant_chapters: usize,
    /// L1.5 分篇視窗觸發章距。
    pub window_chapters: u64,
}

/// 摘要預算。分段字數由成品壓縮比推導。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SummaryBudgetConfig {
    pub hanzi_per_segment: usize,
    pub words_per_segment: usize,
    /// 防灌水上限倍率，只擋膨脹，不作產出目標。
    pub material_ratio_cap: f64,
    pub tolerance: f64,
    pub soft_floor_ratio: f64,
    pub hard_floor_ratio: f64,
    pub hard_floor_min_hanzi: i64,
}

/// 驗證與 check 門檻。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckThresholds {
    pub density_skeleton_per_10k: f64,
    pub density_entities_per_10k: f64,
    pub mention_min_count: usize,
    pub mention_cross_min_count: usize,
    pub dup_warn_dice: f64,
    pub dup_fail_dice: f64,
    pub adjacent_dice: f64,
    pub adjacent_shared_bigrams: usize,
    pub nonadjacent_dice: f64,
    pub nonadjacent_shared_bigrams: usize,
    pub nonadjacent_coverage: f64,
    pub nonadjacent_strong_dice: f64,
    pub nonadjacent_strong_coverage: f64,
    pub nonadjacent_fail_groups: usize,
    pub clause_echo_dice: f64,
    pub clause_echo_shared_bigrams: usize,
    pub clause_echo_containment: f64,
}

/// preprocess 分批。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchConfig {
    pub target_chapters: usize,
    pub target_hanzi: f64,
    pub max_chapters: usize,
}

/// 合併 CLI 覆寫後的最終設定。序列化落盤為快照，鎖住當時參數。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedConfig {
    pub preset: Preset,
    pub l1: L1BudgetConfig,
    pub state: StateConfig,
    pub summary: SummaryBudgetConfig,
    pub check: CheckThresholds,
    pub batch: BatchConfig,
}

/// CLI 個別覆寫。None 表示沿用 preset 值。
#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub hanzi_per_segment: Option<usize>,
    pub words_per_segment: Option<usize>,
    pub material_ratio_cap: Option<f64>,
    pub tolerance: Option<f64>,
    pub skeleton_divisor: Option<f64>,
}

/// 乾淨轉換率中位與實測引文比值，推導骨架除數用。
pub const CLEAN_CONVERSION: f64 = 0.85;
pub const QUOTE_RATIO: f64 = 0.42;

fn skeleton_divisor(finished_ratio: f64) -> f64 {
    // 成品 = 骨架 × (1 + 引文比值) × 轉換率，骨架 = 原文 / 除數，
    // 成品壓縮比 = 除數 / ((1 + 引文比值) × 轉換率)。
    (finished_ratio * (1.0 + QUOTE_RATIO) * CLEAN_CONVERSION).round()
}

impl ResolvedConfig {
    pub fn from_preset(preset: Preset) -> Self {
        let (finished_ratio, quotes, state_target, state_hard, cards) = match preset {
            // 150:1，超長注水網文與純事件索引。
            Preset::Compact => (150.0, (3, 5), 7168, 8192, 80),
            // 90:1，絕大多數長篇的標準劇情回顧，貼近原神盲測 99:1。
            Preset::Default => (90.0, (3, 8), 7168, 8192, 80),
            // 60:1，高密度輕小說、懸疑推理與短中篇精讀。
            Preset::Detailed => (60.0, (5, 12), 12288, 16384, 120),
        };
        let divisor = skeleton_divisor(finished_ratio);
        let hanzi_per_segment = 20_000usize;
        Self {
            preset,
            l1: L1BudgetConfig {
                finished_ratio,
                skeleton_divisor: divisor,
                // 敘述欄位維持比骨架窄，沿用舊 128:160 比例。
                field_divisor: (divisor * 1.25).round(),
                limit_tolerance: 0.15,
                limit_floor: 100,
                quotes_min: quotes.0,
                quotes_max: quotes.1,
                short_field_max: 40,
                fragment_min_hanzi: 8,
                fragment_max_hanzi: 120,
            },
            state: StateConfig {
                state_target_bytes: state_target,
                state_hard_bytes: state_hard,
                memory_entity_limit: cards,
                memory_thread_limit: cards,
                dormant_chapters: 300,
                window_chapters: 300,
            },
            summary: SummaryBudgetConfig {
                hanzi_per_segment,
                words_per_segment: (hanzi_per_segment as f64 / finished_ratio).round() as usize,
                material_ratio_cap: 1.2,
                tolerance: 0.1,
                soft_floor_ratio: 0.65,
                hard_floor_ratio: 0.30,
                hard_floor_min_hanzi: 50,
            },
            check: CheckThresholds {
                density_skeleton_per_10k: 1.0,
                density_entities_per_10k: 1.2,
                mention_min_count: 5,
                mention_cross_min_count: 3,
                dup_warn_dice: 0.55,
                dup_fail_dice: 0.75,
                adjacent_dice: 0.18,
                adjacent_shared_bigrams: 5,
                nonadjacent_dice: 0.18,
                nonadjacent_shared_bigrams: 5,
                nonadjacent_coverage: 0.25,
                nonadjacent_strong_dice: 0.28,
                nonadjacent_strong_coverage: 0.35,
                nonadjacent_fail_groups: 3,
                clause_echo_dice: 0.25,
                clause_echo_shared_bigrams: 3,
                clause_echo_containment: 0.30,
            },
            batch: BatchConfig {
                target_chapters: 20,
                target_hanzi: 47_500.0,
                max_chapters: 25,
            },
        }
    }

    /// 由 preset 加覆寫解算新設定。主流程多以快照為底疊加覆寫，
    /// 本函數供測試與無快照新書的等價路徑使用。
    #[allow(dead_code)]
    pub fn resolve(preset: Preset, overrides: &Overrides) -> Result<Self> {
        let mut cfg = Self::from_preset(preset);
        cfg.apply_overrides(overrides)?;
        Ok(cfg)
    }

    /// 把 CLI 覆寫套到既有設定上並驗證。書級快照比對與
    /// --force 重匯入沿用快照時，只疊加本次明確給的覆寫，
    /// 快照原有的覆寫不遺失。
    pub fn apply_overrides(&mut self, overrides: &Overrides) -> Result<()> {
        if let Some(v) = overrides.hanzi_per_segment {
            self.summary.hanzi_per_segment = v;
            if overrides.words_per_segment.is_none() {
                // 未覆寫每段字數時依成品壓縮比隨分段預算縮放。
                self.summary.words_per_segment =
                    ((v as f64 / self.l1.finished_ratio).round() as usize).max(1);
            }
        }
        if let Some(v) = overrides.words_per_segment {
            self.summary.words_per_segment = v;
        }
        if let Some(v) = overrides.material_ratio_cap {
            self.summary.material_ratio_cap = v;
        }
        if let Some(v) = overrides.tolerance {
            self.summary.tolerance = v;
        }
        if let Some(v) = overrides.skeleton_divisor {
            self.l1.skeleton_divisor = v;
        }
        self.validate()
    }

    /// 啟動前合法性檢查。軟下限小於目標小於上限，推導素材不低於
    /// 目標成品，素材必大於成品不走膨脹。
    pub fn validate(&self) -> Result<()> {
        let s = &self.summary;
        if s.hanzi_per_segment == 0 || s.words_per_segment == 0 {
            bail!("每段原文漢字與每段字數至少 1");
        }
        if !(0.9..=1.2).contains(&s.material_ratio_cap) {
            bail!("素材倍率須在 0.9 到 1.2 之間");
        }
        if !(0.0..1.0).contains(&s.tolerance) {
            bail!("容差須在 0 與 1 之間");
        }
        if !(0.0 < s.soft_floor_ratio && s.soft_floor_ratio < 1.0) {
            bail!("軟下限比例須在 0 與 1 之間，軟下限小於目標");
        }
        if s.hard_floor_ratio >= s.soft_floor_ratio {
            bail!("災難底線比例須小於軟下限比例");
        }
        if self.l1.skeleton_divisor <= 0.0 || self.l1.field_divisor <= 0.0 {
            bail!("骨架與欄位除數須為正");
        }
        if self.l1.quotes_min == 0 || self.l1.quotes_min > self.l1.quotes_max {
            bail!("引文則數下限須至少 1 且不大於上限");
        }
        if self.state.state_target_bytes > self.state.state_hard_bytes {
            bail!("state 目標上限不得超過硬限");
        }
        // 素材必大於成品：推導素材量（骨架加引文）須不低於目標成品。
        // 以每段原文漢字為基準，素材估計 = 原文 / 素材壓縮比。
        let material = s.hanzi_per_segment as f64 / self.l1.material_ratio_estimate(QUOTE_RATIO);
        if material < s.words_per_segment as f64 {
            bail!(
                "推導素材 {material:.0} 字低於目標成品 {} 字，素材必大於成品，請加厚骨架或下調每段字數",
                s.words_per_segment
            );
        }
        Ok(())
    }

    /// 設定快照，序列化進產物 metadata。
    pub fn snapshot(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("ResolvedConfig 可序列化")
    }

    /// 與另一份設定的欄位差異，逐項列「路徑：本值 ≠ 對方值」。
    /// 書級快照與 CLI 明確給的 preset 或覆寫不一致時，錯誤訊息用。
    pub fn diff(&self, other: &Self) -> Vec<String> {
        fn walk(path: &str, a: &serde_json::Value, b: &serde_json::Value, out: &mut Vec<String>) {
            match (a, b) {
                (serde_json::Value::Object(x), serde_json::Value::Object(y)) => {
                    for (key, value) in x {
                        let child = if path.is_empty() {
                            key.clone()
                        } else {
                            format!("{path}.{key}")
                        };
                        walk(
                            &child,
                            value,
                            y.get(key).unwrap_or(&serde_json::Value::Null),
                            out,
                        );
                    }
                }
                _ if a != b => out.push(format!("{path}：快照 {a} ≠ CLI {b}")),
                _ => {}
            }
        }
        let mut out = Vec::new();
        walk("", &self.snapshot(), &other.snapshot(), &mut out);
        out
    }
}

impl Overrides {
    /// CLI 是否明確給了任一覆寫。
    pub fn any(&self) -> bool {
        self.hanzi_per_segment.is_some()
            || self.words_per_segment.is_some()
            || self.material_ratio_cap.is_some()
            || self.tolerance.is_some()
            || self.skeleton_divisor.is_some()
    }
}

impl Default for ResolvedConfig {
    fn default() -> Self {
        Self::from_preset(Preset::Default)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_derive_material_above_finished() {
        for (preset, ratio, divisor) in [
            (Preset::Compact, 150.0, 181.0),
            (Preset::Default, 90.0, 109.0),
            (Preset::Detailed, 60.0, 72.0),
        ] {
            let cfg = ResolvedConfig::from_preset(preset);
            assert_eq!(cfg.l1.finished_ratio, ratio);
            assert_eq!(cfg.l1.skeleton_divisor, divisor);
            cfg.validate().unwrap();
            // 素材壓縮比窄於成品壓縮比，素材量大於成品量。
            let material_ratio = cfg.l1.material_ratio_estimate(QUOTE_RATIO);
            assert!(material_ratio < ratio, "{preset:?} 素材須厚於成品");
            // 乾淨轉換率 0.80–0.95 下成品落在目標附近，不需膨脹。
            for conversion in [0.80, 0.85, 0.95] {
                let finished = divisor / ((1.0 + QUOTE_RATIO) * conversion);
                assert!(
                    (finished / ratio - 1.0).abs() < 0.15,
                    "{preset:?} 轉換率 {conversion} 成品 {finished:.1} 偏離 {ratio}"
                );
            }
        }
    }

    #[test]
    fn skeleton_limit_scales_without_fixed_clamp() {
        let cfg = ResolvedConfig::default();
        // 典型批次 43833 字，除以 109 加 15% 容差帶。
        assert_eq!(cfg.l1.skeleton_limit(43_833), 463);
        // 大批次不再被 550 夾死，小批次不被 300 抬高。
        assert!(cfg.l1.skeleton_limit(200_000) > 550);
        assert_eq!(cfg.l1.skeleton_limit(1_000), 100);
    }

    #[test]
    fn overrides_merge_and_validate() {
        let cfg = ResolvedConfig::resolve(
            Preset::Default,
            &Overrides {
                words_per_segment: Some(500),
                ..Default::default()
            },
        );
        // 20000 字一段給 500 字是 40:1，素材撐不起，啟動前擋下。
        assert!(cfg.is_err());
        let cfg = ResolvedConfig::resolve(
            Preset::Detailed,
            &Overrides {
                tolerance: Some(0.2),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cfg.summary.tolerance, 0.2);
        assert_eq!(cfg.summary.words_per_segment, 333);
    }

    #[test]
    fn snapshot_round_trips() {
        let cfg = ResolvedConfig::from_preset(Preset::Compact);
        let snap = cfg.snapshot();
        let back: ResolvedConfig = serde_json::from_value(snap).unwrap();
        assert_eq!(back, cfg);
    }
}
