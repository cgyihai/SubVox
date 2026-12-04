// SPDX-License-Identifier: GPL-3.0-or-later
//! 蓝光 / BDN XML 语言代码表：ISO 639-2（LOC 官方表，含 T/B 两套代码）。
//!
//! BDN `<Language Code>`、PGS/MUI 流的语言标签都是三字母 ISO 639-2 代码。
//! 下拉前排放常用语种（[`MAINSTREAM`]，T 码 `zho/fra/deu…`），后面是全表（按英文名排序，
//! 同一语言的 B 码变体 `chi/fre/ger…` 一并收录——部分制作软件只认 B 码）。
//!
//! 表本身不含界面翻译：[`display_name`] 与 [`menu_groups`] 接收一个 `lang:<英文名>`
//! 翻译函数，由界面层按当前界面语言提供译文；没有译文就显示英文原名。

/// 下拉前排的常用语种（代码, 英文名）。
pub const MAINSTREAM: &[(&str, &str)] = &[
    ("zho", "Chinese"),
    ("eng", "English"),
    ("jpn", "Japanese"),
    ("kor", "Korean"),
    ("fra", "French"),
    ("deu", "German"),
    ("spa", "Spanish"),
    ("rus", "Russian"),
    ("por", "Portuguese"),
    ("ita", "Italian"),
    ("tha", "Thai"),
    ("vie", "Vietnamese"),
    ("ara", "Arabic"),
    ("hin", "Hindi"),
    ("tur", "Turkish"),
    ("ind", "Indonesian"),
    ("nld", "Dutch"),
    ("pol", "Polish"),
    ("swe", "Swedish"),
    ("ukr", "Ukrainian"),
    ("und", "Undetermined"),
];

/// ISO 639-2 全表（代码, 英文名），按英文名排序。
pub const ALL: &[(&str, &str)] = &[
    ("abk", "Abkhazian"),
    ("ace", "Achinese"),
    ("ach", "Acoli"),
    ("ada", "Adangme"),
    ("ady", "Adyghe"),
    ("aar", "Afar"),
    ("afh", "Afrihili"),
    ("afr", "Afrikaans"),
    ("afa", "Afro-Asiatic languages"),
    ("ain", "Ainu"),
    ("aka", "Akan"),
    ("akk", "Akkadian"),
    ("alb", "Albanian"),
    ("sqi", "Albanian"),
    ("ale", "Aleut"),
    ("alg", "Algonquian languages"),
    ("tut", "Altaic languages"),
    ("amh", "Amharic"),
    ("anp", "Angika"),
    ("apa", "Apache languages"),
    ("ara", "Arabic"),
    ("arg", "Aragonese"),
    ("arp", "Arapaho"),
    ("arw", "Arawak"),
    ("arm", "Armenian"),
    ("hye", "Armenian"),
    ("rup", "Aromanian"),
    ("art", "Artificial languages"),
    ("asm", "Assamese"),
    ("ast", "Asturian"),
    ("ath", "Athapascan languages"),
    ("aus", "Australian languages"),
    ("map", "Austronesian languages"),
    ("ava", "Avaric"),
    ("ave", "Avestan"),
    ("awa", "Awadhi"),
    ("aym", "Aymara"),
    ("aze", "Azerbaijani"),
    ("ban", "Balinese"),
    ("bat", "Baltic languages"),
    ("bal", "Baluchi"),
    ("bam", "Bambara"),
    ("bai", "Bamileke languages"),
    ("bad", "Banda languages"),
    ("bnt", "Bantu languages"),
    ("bas", "Basa"),
    ("bak", "Bashkir"),
    ("baq", "Basque"),
    ("eus", "Basque"),
    ("btk", "Batak languages"),
    ("bej", "Beja"),
    ("bel", "Belarusian"),
    ("bem", "Bemba"),
    ("ben", "Bengali"),
    ("ber", "Berber languages"),
    ("bho", "Bhojpuri"),
    ("bih", "Bihari languages"),
    ("bik", "Bikol"),
    ("bin", "Bini"),
    ("bis", "Bislama"),
    ("byn", "Blin"),
    ("zbl", "Blissymbols"),
    ("bos", "Bosnian"),
    ("bra", "Braj"),
    ("bre", "Breton"),
    ("bug", "Buginese"),
    ("bul", "Bulgarian"),
    ("bua", "Buriat"),
    ("bur", "Burmese"),
    ("mya", "Burmese"),
    ("cad", "Caddo"),
    ("cat", "Catalan"),
    ("cau", "Caucasian languages"),
    ("ceb", "Cebuano"),
    ("cel", "Celtic languages"),
    ("cai", "Central American Indian languages"),
    ("khm", "Central Khmer"),
    ("chg", "Chagatai"),
    ("cmc", "Chamic languages"),
    ("cha", "Chamorro"),
    ("che", "Chechen"),
    ("chr", "Cherokee"),
    ("chy", "Cheyenne"),
    ("chb", "Chibcha"),
    ("nya", "Chichewa"),
    ("chi", "Chinese"),
    ("zho", "Chinese"),
    ("chn", "Chinook jargon"),
    ("chp", "Chipewyan"),
    ("cho", "Choctaw"),
    ("chu", "Church Slavic"),
    ("chk", "Chuukese"),
    ("chv", "Chuvash"),
    ("nwc", "Classical Newari"),
    ("syc", "Classical Syriac"),
    ("cop", "Coptic"),
    ("cor", "Cornish"),
    ("cos", "Corsican"),
    ("cre", "Cree"),
    ("mus", "Creek"),
    ("crp", "Creoles and pidgins"),
    ("cpe", "Creoles and pidgins, English based"),
    ("cpf", "Creoles and pidgins, French-based"),
    ("cpp", "Creoles and pidgins, Portuguese-based"),
    ("crh", "Crimean Tatar"),
    ("hrv", "Croatian"),
    ("cus", "Cushitic languages"),
    ("ces", "Czech"),
    ("cze", "Czech"),
    ("dak", "Dakota"),
    ("dan", "Danish"),
    ("dar", "Dargwa"),
    ("del", "Delaware"),
    ("din", "Dinka"),
    ("div", "Divehi"),
    ("doi", "Dogri"),
    ("dra", "Dravidian languages"),
    ("dua", "Duala"),
    ("dut", "Dutch"),
    ("nld", "Dutch"),
    ("dum", "Dutch, Middle (ca.1050-1350)"),
    ("dyu", "Dyula"),
    ("dzo", "Dzongkha"),
    ("frs", "Eastern Frisian"),
    ("efi", "Efik"),
    ("egy", "Egyptian (Ancient)"),
    ("eka", "Ekajuk"),
    ("elx", "Elamite"),
    ("eng", "English"),
    ("enm", "English, Middle (1100-1500)"),
    ("ang", "English, Old (ca.450-1100)"),
    ("myv", "Erzya"),
    ("epo", "Esperanto"),
    ("est", "Estonian"),
    ("ewe", "Ewe"),
    ("ewo", "Ewondo"),
    ("fan", "Fang"),
    ("fat", "Fanti"),
    ("fao", "Faroese"),
    ("fij", "Fijian"),
    ("fil", "Filipino"),
    ("fin", "Finnish"),
    ("fiu", "Finno-Ugrian languages"),
    ("fon", "Fon"),
    ("fra", "French"),
    ("fre", "French"),
    ("frm", "French, Middle (ca.1400-1600)"),
    ("fro", "French, Old (842-ca.1400)"),
    ("fur", "Friulian"),
    ("ful", "Fulah"),
    ("gaa", "Ga"),
    ("gla", "Gaelic"),
    ("car", "Galibi Carib"),
    ("glg", "Galician"),
    ("lug", "Ganda"),
    ("gay", "Gayo"),
    ("gba", "Gbaya"),
    ("gez", "Geez"),
    ("geo", "Georgian"),
    ("kat", "Georgian"),
    ("deu", "German"),
    ("ger", "German"),
    ("gmh", "German, Middle High (ca.1050-1500)"),
    ("goh", "German, Old High (ca.750-1050)"),
    ("gem", "Germanic languages"),
    ("gil", "Gilbertese"),
    ("gon", "Gondi"),
    ("gor", "Gorontalo"),
    ("got", "Gothic"),
    ("grb", "Grebo"),
    ("grc", "Greek, Ancient (to 1453)"),
    ("grn", "Guarani"),
    ("guj", "Gujarati"),
    ("gwi", "Gwich'in"),
    ("hai", "Haida"),
    ("hat", "Haitian"),
    ("hau", "Hausa"),
    ("haw", "Hawaiian"),
    ("heb", "Hebrew"),
    ("her", "Herero"),
    ("hil", "Hiligaynon"),
    ("him", "Himachali languages"),
    ("hin", "Hindi"),
    ("hmo", "Hiri Motu"),
    ("hit", "Hittite"),
    ("hmn", "Hmong"),
    ("hun", "Hungarian"),
    ("hup", "Hupa"),
    ("iba", "Iban"),
    ("ice", "Icelandic"),
    ("isl", "Icelandic"),
    ("ido", "Ido"),
    ("ibo", "Igbo"),
    ("ijo", "Ijo languages"),
    ("ilo", "Iloko"),
    ("smn", "Inari Sami"),
    ("inc", "Indic languages"),
    ("ine", "Indo-European languages"),
    ("ind", "Indonesian"),
    ("inh", "Ingush"),
    (
        "ina",
        "Interlingua (International Auxiliary Language Association)",
    ),
    ("ile", "Interlingue"),
    ("iku", "Inuktitut"),
    ("ipk", "Inupiaq"),
    ("ira", "Iranian languages"),
    ("gle", "Irish"),
    ("mga", "Irish, Middle (900-1200)"),
    ("sga", "Irish, Old (to 900)"),
    ("iro", "Iroquoian languages"),
    ("ita", "Italian"),
    ("jpn", "Japanese"),
    ("jav", "Javanese"),
    ("jrb", "Judeo-Arabic"),
    ("jpr", "Judeo-Persian"),
    ("kbd", "Kabardian"),
    ("kab", "Kabyle"),
    ("kac", "Kachin"),
    ("kal", "Kalaallisut"),
    ("xal", "Kalmyk"),
    ("kam", "Kamba"),
    ("kan", "Kannada"),
    ("kau", "Kanuri"),
    ("kaa", "Kara-Kalpak"),
    ("krc", "Karachay-Balkar"),
    ("krl", "Karelian"),
    ("kar", "Karen languages"),
    ("kas", "Kashmiri"),
    ("csb", "Kashubian"),
    ("kaw", "Kawi"),
    ("kaz", "Kazakh"),
    ("kha", "Khasi"),
    ("khi", "Khoisan languages"),
    ("kho", "Khotanese"),
    ("kik", "Kikuyu"),
    ("kmb", "Kimbundu"),
    ("kin", "Kinyarwanda"),
    ("kir", "Kirghiz"),
    ("tlh", "Klingon"),
    ("kom", "Komi"),
    ("kon", "Kongo"),
    ("kok", "Konkani"),
    ("kor", "Korean"),
    ("kos", "Kosraean"),
    ("kpe", "Kpelle"),
    ("kro", "Kru languages"),
    ("kua", "Kuanyama"),
    ("kum", "Kumyk"),
    ("kur", "Kurdish"),
    ("kru", "Kurukh"),
    ("kut", "Kutenai"),
    ("lad", "Ladino"),
    ("lah", "Lahnda"),
    ("lam", "Lamba"),
    ("day", "Land Dayak languages"),
    ("lao", "Lao"),
    ("lat", "Latin"),
    ("lav", "Latvian"),
    ("lez", "Lezghian"),
    ("lim", "Limburgan"),
    ("lin", "Lingala"),
    ("lit", "Lithuanian"),
    ("jbo", "Lojban"),
    ("nds", "Low German"),
    ("dsb", "Lower Sorbian"),
    ("loz", "Lozi"),
    ("lub", "Luba-Katanga"),
    ("lua", "Luba-Lulua"),
    ("lui", "Luiseno"),
    ("smj", "Lule Sami"),
    ("lun", "Lunda"),
    ("luo", "Luo (Kenya and Tanzania)"),
    ("lus", "Lushai"),
    ("ltz", "Luxembourgish"),
    ("mac", "Macedonian"),
    ("mkd", "Macedonian"),
    ("mad", "Madurese"),
    ("mag", "Magahi"),
    ("mai", "Maithili"),
    ("mak", "Makasar"),
    ("mlg", "Malagasy"),
    ("may", "Malay"),
    ("msa", "Malay"),
    ("mal", "Malayalam"),
    ("mlt", "Maltese"),
    ("mnc", "Manchu"),
    ("mdr", "Mandar"),
    ("man", "Mandingo"),
    ("mni", "Manipuri"),
    ("mno", "Manobo languages"),
    ("glv", "Manx"),
    ("mao", "Maori"),
    ("mri", "Maori"),
    ("arn", "Mapudungun"),
    ("mar", "Marathi"),
    ("chm", "Mari"),
    ("mah", "Marshallese"),
    ("mwr", "Marwari"),
    ("mas", "Masai"),
    ("myn", "Mayan languages"),
    ("men", "Mende"),
    ("mic", "Mi'kmaq"),
    ("min", "Minangkabau"),
    ("mwl", "Mirandese"),
    ("ell", "Modern Greek (1453-)"),
    ("gre", "Modern Greek (1453-)"),
    ("moh", "Mohawk"),
    ("mdf", "Moksha"),
    ("mkh", "Mon-Khmer languages"),
    ("lol", "Mongo"),
    ("mon", "Mongolian"),
    ("cnr", "Montenegrin"),
    ("mos", "Mossi"),
    ("mul", "Multiple languages"),
    ("mun", "Munda languages"),
    ("nqo", "N'Ko"),
    ("nah", "Nahuatl languages"),
    ("nau", "Nauru"),
    ("nav", "Navajo"),
    ("ndo", "Ndonga"),
    ("nap", "Neapolitan"),
    ("new", "Nepal Bhasa"),
    ("nep", "Nepali"),
    ("nia", "Nias"),
    ("nic", "Niger-Kordofanian languages"),
    ("ssa", "Nilo-Saharan languages"),
    ("niu", "Niuean"),
    ("zxx", "No linguistic content"),
    ("nog", "Nogai"),
    ("non", "Norse, Old"),
    ("nai", "North American Indian languages"),
    ("nde", "North Ndebele"),
    ("frr", "Northern Frisian"),
    ("sme", "Northern Sami"),
    ("nor", "Norwegian"),
    ("nob", "Norwegian Bokmål"),
    ("nno", "Norwegian Nynorsk"),
    ("nub", "Nubian languages"),
    ("nym", "Nyamwezi"),
    ("nyn", "Nyankole"),
    ("nyo", "Nyoro"),
    ("nzi", "Nzima"),
    ("oci", "Occitan (post 1500)"),
    ("arc", "Official Aramaic (700-300 BCE)"),
    ("oji", "Ojibwa"),
    ("ori", "Oriya"),
    ("orm", "Oromo"),
    ("osa", "Osage"),
    ("oss", "Ossetian"),
    ("oto", "Otomian languages"),
    ("pal", "Pahlavi"),
    ("pau", "Palauan"),
    ("pli", "Pali"),
    ("pam", "Pampanga"),
    ("pag", "Pangasinan"),
    ("pan", "Panjabi"),
    ("pap", "Papiamento"),
    ("paa", "Papuan languages"),
    ("nso", "Pedi"),
    ("fas", "Persian"),
    ("per", "Persian"),
    ("peo", "Persian, Old (ca.600-400 B.C.)"),
    ("phi", "Philippine languages"),
    ("phn", "Phoenician"),
    ("pon", "Pohnpeian"),
    ("pol", "Polish"),
    ("por", "Portuguese"),
    ("pra", "Prakrit languages"),
    ("pro", "Provençal, Old (to 1500)"),
    ("pus", "Pushto"),
    ("que", "Quechua"),
    ("raj", "Rajasthani"),
    ("rap", "Rapanui"),
    ("rar", "Rarotongan"),
    ("roa", "Romance languages"),
    ("ron", "Romanian"),
    ("rum", "Romanian"),
    ("roh", "Romansh"),
    ("rom", "Romany"),
    ("run", "Rundi"),
    ("rus", "Russian"),
    ("sal", "Salishan languages"),
    ("sam", "Samaritan Aramaic"),
    ("smi", "Sami languages"),
    ("smo", "Samoan"),
    ("sad", "Sandawe"),
    ("sag", "Sango"),
    ("san", "Sanskrit"),
    ("sat", "Santali"),
    ("srd", "Sardinian"),
    ("sas", "Sasak"),
    ("sco", "Scots"),
    ("sel", "Selkup"),
    ("sem", "Semitic languages"),
    ("srp", "Serbian"),
    ("srr", "Serer"),
    ("shn", "Shan"),
    ("sna", "Shona"),
    ("iii", "Sichuan Yi"),
    ("scn", "Sicilian"),
    ("sid", "Sidamo"),
    ("sgn", "Sign Languages"),
    ("bla", "Siksika"),
    ("snd", "Sindhi"),
    ("sin", "Sinhala"),
    ("sit", "Sino-Tibetan languages"),
    ("sio", "Siouan languages"),
    ("sms", "Skolt Sami"),
    ("den", "Slave (Athapascan)"),
    ("sla", "Slavic languages"),
    ("slk", "Slovak"),
    ("slo", "Slovak"),
    ("slv", "Slovenian"),
    ("sog", "Sogdian"),
    ("som", "Somali"),
    ("son", "Songhai languages"),
    ("snk", "Soninke"),
    ("wen", "Sorbian languages"),
    ("sot", "Sotho, Southern"),
    ("sai", "South American Indian languages"),
    ("nbl", "South Ndebele"),
    ("alt", "Southern Altai"),
    ("sma", "Southern Sami"),
    ("spa", "Spanish"),
    ("srn", "Sranan Tongo"),
    ("zgh", "Standard Moroccan Tamazight"),
    ("suk", "Sukuma"),
    ("sux", "Sumerian"),
    ("sun", "Sundanese"),
    ("sus", "Susu"),
    ("swa", "Swahili"),
    ("ssw", "Swati"),
    ("swe", "Swedish"),
    ("gsw", "Swiss German"),
    ("syr", "Syriac"),
    ("tgl", "Tagalog"),
    ("tah", "Tahitian"),
    ("tai", "Tai languages"),
    ("tgk", "Tajik"),
    ("tmh", "Tamashek"),
    ("tam", "Tamil"),
    ("tat", "Tatar"),
    ("tel", "Telugu"),
    ("ter", "Tereno"),
    ("tet", "Tetum"),
    ("tha", "Thai"),
    ("bod", "Tibetan"),
    ("tib", "Tibetan"),
    ("tig", "Tigre"),
    ("tir", "Tigrinya"),
    ("tem", "Timne"),
    ("tiv", "Tiv"),
    ("dgr", "Tlicho"),
    ("tli", "Tlingit"),
    ("tpi", "Tok Pisin"),
    ("tkl", "Tokelau"),
    ("tog", "Tonga (Nyasa)"),
    ("ton", "Tonga (Tonga Islands)"),
    ("tsi", "Tsimshian"),
    ("tso", "Tsonga"),
    ("tsn", "Tswana"),
    ("tum", "Tumbuka"),
    ("tup", "Tupi languages"),
    ("tur", "Turkish"),
    ("ota", "Turkish, Ottoman (1500-1928)"),
    ("tuk", "Turkmen"),
    ("tvl", "Tuvalu"),
    ("tyv", "Tuvinian"),
    ("twi", "Twi"),
    ("udm", "Udmurt"),
    ("uga", "Ugaritic"),
    ("uig", "Uighur"),
    ("ukr", "Ukrainian"),
    ("umb", "Umbundu"),
    ("mis", "Uncoded languages"),
    ("und", "Undetermined"),
    ("hsb", "Upper Sorbian"),
    ("urd", "Urdu"),
    ("uzb", "Uzbek"),
    ("vai", "Vai"),
    ("ven", "Venda"),
    ("vie", "Vietnamese"),
    ("vol", "Volapük"),
    ("vot", "Votic"),
    ("wak", "Wakashan languages"),
    ("wln", "Walloon"),
    ("war", "Waray"),
    ("was", "Washo"),
    ("cym", "Welsh"),
    ("wel", "Welsh"),
    ("fry", "Western Frisian"),
    ("wal", "Wolaitta"),
    ("wol", "Wolof"),
    ("xho", "Xhosa"),
    ("sah", "Yakut"),
    ("yao", "Yao"),
    ("yap", "Yapese"),
    ("yid", "Yiddish"),
    ("yor", "Yoruba"),
    ("ypk", "Yupik languages"),
    ("znd", "Zande languages"),
    ("zap", "Zapotec"),
    ("zza", "Zaza"),
    ("zen", "Zenaga"),
    ("zha", "Zhuang"),
    ("zul", "Zulu"),
    ("zun", "Zuni"),
];

/// 语言英文名 → 界面显示名：优先 `lang:<名>` 译文，没有就英文原名。
pub fn display_name(tr: &dyn Fn(&str) -> String, name: &str) -> String {
    let key = format!("lang:{name}");
    let shown = tr(&key);
    if shown == key {
        name.to_string()
    } else {
        shown
    }
}

/// 语言下拉的候选项（代码, 显示名）。
pub type LangEntry = (&'static str, String);

/// 语言下拉的两段候选：`(常用, 其余)`。
///
/// `typed` 是输入框当前文本：为空或恰好是某个已知代码（用户选定了）时给全表；
/// 否则按「代码前缀 / 英文名 / 译名包含」过滤——边打字边收窄，实现「可输入的下拉」。
/// 过滤后一条都没有就退回全表（打了个表里没有的自定义码时仍能点开看到全部）。
/// `tr` 翻译英文名（msgid），显示成 `zho · 中文`。
pub fn menu_groups(typed: &str, tr: &dyn Fn(&str) -> String) -> (Vec<LangEntry>, Vec<LangEntry>) {
    let typed = typed.trim().to_lowercase();
    let known = ALL.iter().any(|(code, _)| *code == typed);
    let build = |filter: bool| {
        let keep = |code: &str, name: &str, shown: &str| {
            !filter
                || code.starts_with(&typed)
                || name.to_lowercase().contains(&typed)
                || shown.to_lowercase().contains(&typed)
        };
        let entry = |code: &'static str, name: &'static str| {
            let shown = display_name(tr, name);
            keep(code, name, &shown).then(|| (code, format!("{code} · {shown}")))
        };
        let main: Vec<LangEntry> = MAINSTREAM.iter().filter_map(|(c, n)| entry(c, n)).collect();
        let rest: Vec<LangEntry> = ALL
            .iter()
            .filter(|(c, _)| !MAINSTREAM.iter().any(|(m, _)| m == c))
            .filter_map(|(c, n)| entry(c, n))
            .collect();
        (main, rest)
    };
    if typed.is_empty() || known {
        return build(false);
    }
    let filtered = build(true);
    if filtered.0.is_empty() && filtered.1.is_empty() {
        build(false)
    } else {
        filtered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ident(s: &str) -> String {
        s.to_string()
    }

    #[test]
    fn tables_are_well_formed() {
        for (code, name) in ALL.iter().chain(MAINSTREAM) {
            assert_eq!(code.len(), 3, "{code}");
            assert!(code.bytes().all(|b| b.is_ascii_lowercase()), "{code}");
            assert!(!name.is_empty());
        }
        // 蓝光常用码都在全表里，zho/eng/jpn 排在前三。
        for (code, _) in MAINSTREAM {
            assert!(ALL.iter().any(|(c, _)| c == code), "{code}");
        }
        assert_eq!(
            &MAINSTREAM[..3].iter().map(|e| e.0).collect::<Vec<_>>(),
            &["zho", "eng", "jpn"]
        );
        // T 码与 B 码两套都收录。
        for code in ["zho", "chi", "fra", "fre", "deu", "ger"] {
            assert!(ALL.iter().any(|(c, _)| *c == code), "{code}");
        }
    }

    #[test]
    fn display_name_prefers_namespaced_translation_then_english() {
        let tr = |k: &str| match k {
            "lang:Chinese" => "中文".to_string(),
            other => other.to_string(),
        };
        assert_eq!(display_name(&tr, "Chinese"), "中文");
        assert_eq!(display_name(&tr, "Klingon"), "Klingon");
        let (main, _) = menu_groups("", &tr);
        assert_eq!(main[0], ("zho", "zho · 中文".to_string()));
    }

    #[test]
    fn full_list_when_empty_or_known_code() {
        let all = menu_groups("", &ident);
        assert_eq!(all.0.len(), MAINSTREAM.len());
        assert_eq!(all.0.len() + all.1.len(), ALL.len());
        let selected = menu_groups("zho", &ident);
        assert_eq!(selected.0.len() + selected.1.len(), ALL.len());
    }

    #[test]
    fn typing_filters_by_code_prefix_and_name() {
        let (main, rest) = menu_groups("ja", &ident);
        assert!(main.iter().any(|(c, _)| *c == "jpn"));
        assert!(rest.iter().any(|(c, _)| *c == "jav"));
        let (main, rest) = menu_groups("korea", &ident);
        assert_eq!((main.len(), rest.len()), (1, 0));
    }

    #[test]
    fn unmatched_text_falls_back_to_full_list() {
        let (main, rest) = menu_groups("xyz123", &ident);
        assert_eq!(main.len() + rest.len(), ALL.len());
    }
}
