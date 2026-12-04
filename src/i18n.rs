// SPDX-License-Identifier: GPL-3.0-or-later
//! 界面语言：中文 / English。
//!
//! ## 为什么是"两段原文并排写"而不是资源表
//!
//! 界面上的每一句话都写成 `t("中文", "English")` 或
//! `tr!("中文 {n}", "English {n}")`，两种语言挨在一起：
//!
//! * 改一句中文时英文就在眼前，不会一边改了另一边忘了；
//! * 不存在"键写错了显示成键名"这类只有运行时才看得到的错；
//! * 格式化参数由编译器对两边分别检查。
//!
//! 当前语言是一个进程级的原子量：界面线程每帧读它，切换后下一帧整屏就换过来，
//! 不需要把语言参数层层传进每个画控件的函数里。
//!
//! CLI 自己的输出（日志里的原文）不翻译——那是排错的原始线索，改写反而添乱。

use std::sync::atomic::{AtomicU8, Ordering};

/// 界面语言。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Zh,
    En,
}

impl Lang {
    pub const ALL: [Self; 2] = [Self::Zh, Self::En];

    /// 下拉里显示的名字：各用各自的语言写，看不懂当前语言的人也认得出自己那一项。
    pub fn native_name(self) -> &'static str {
        match self {
            Self::Zh => "简体中文",
            Self::En => "English",
        }
    }

    /// 标题栏上的短代号。
    pub fn code(self) -> &'static str {
        match self {
            Self::Zh => "ZH",
            Self::En => "EN",
        }
    }

    /// 配置文件里的取值。
    pub fn as_key(self) -> &'static str {
        match self {
            Self::Zh => "zh",
            Self::En => "en",
        }
    }

    pub fn from_key(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "zh" | "zh-cn" | "chs" => Some(Self::Zh),
            "en" | "en-us" | "eng" => Some(Self::En),
            _ => None,
        }
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

/// 当前语言。
pub fn lang() -> Lang {
    match LANG.load(Ordering::Relaxed) {
        1 => Lang::En,
        _ => Lang::Zh,
    }
}

/// 切换语言。下一帧起整屏生效。
pub fn set_lang(l: Lang) {
    LANG.store(
        match l {
            Lang::Zh => 0,
            Lang::En => 1,
        },
        Ordering::Relaxed,
    );
}

/// 当前是不是英文。
pub fn is_en() -> bool {
    lang() == Lang::En
}

/// 按当前语言二选一（不带格式化参数的短句）。
pub fn t(zh: &'static str, en: &'static str) -> &'static str {
    if is_en() { en } else { zh }
}

/// 带格式化参数的句子：`tr!("已导入 {n} 个文件", "Imported {n} files")`。
///
/// 两段都是完整的 `format!` 串，参数可以按名字就地捕获，也可以跟在后面传。
#[macro_export]
macro_rules! tr {
    ($zh:literal, $en:literal $(,)?) => {
        if $crate::i18n::is_en() {
            format!($en)
        } else {
            format!($zh)
        }
    };
    ($zh:literal, $en:literal, $($arg:tt)*) => {
        if $crate::i18n::is_en() {
            format!($en, $($arg)*)
        } else {
            format!($zh, $($arg)*)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_keys_round_trip() {
        for l in Lang::ALL {
            assert_eq!(Lang::from_key(l.as_key()), Some(l));
        }
        assert_eq!(Lang::from_key(" EN "), Some(Lang::En));
        assert_eq!(Lang::from_key("fr"), None);
    }

    /// 默认中文：这组工具的用户与原来两个程序是同一群人。
    #[test]
    fn test_default_is_chinese() {
        assert_eq!(lang(), Lang::Zh);
        let n = 3;
        assert_eq!(crate::tr!("共 {n} 个", "{n} total"), "共 3 个");
        assert_eq!(t("开始", "Start"), "开始");
    }
}
