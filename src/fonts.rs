//! Installed monospace fonts, with Nerd Font icons and color emoji as fallbacks.

use eframe::egui::{Context, FontData, FontDefinitions, FontFamily};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const NERD_SYMBOLS: &[u8] = include_bytes!("../assets/SymbolsNerdFontMono-Regular.ttf");

const PREFERRED: [&str; 8] = [
    "Cascadia Mono",
    "Cascadia Code",
    "Consolas",
    "SF Mono",
    "Menlo",
    "JetBrains Mono",
    "DejaVu Sans Mono",
    "Liberation Mono",
];

#[derive(Clone, Debug)]
pub struct Faces {
    pub regular: FontFamily,
    pub bold: FontFamily,
    /// Same font, but preferring color emoji: used for double-width characters only, because
    /// agents use text symbols such as ✳ that emoji fonts would turn into colored tiles.
    pub wide: FontFamily,
}

pub struct Fonts {
    db: fontdb::Database,
    pub families: Vec<String>,
    data: BTreeMap<String, Option<FontData>>,
    wanted: BTreeSet<String>,
    installed: BTreeSet<String>,
    ready: BTreeSet<String>,
}

impl Fonts {
    pub fn new() -> Self {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let families: BTreeSet<String> = db
            .faces()
            .filter(|f| f.monospaced)
            .filter_map(|f| f.families.first().map(|(name, _)| name.clone()))
            .filter(|n| !n.starts_with('@') && !n.contains("Emoji"))
            .collect();
        Self {
            db,
            families: families.into_iter().collect(),
            data: BTreeMap::new(),
            wanted: BTreeSet::from([String::new()]),
            installed: BTreeSet::new(),
            ready: BTreeSet::new(),
        }
    }

    pub fn find(&self, name: &str) -> Option<&String> {
        self.families.iter().find(|f| f.eq_ignore_ascii_case(name.trim()))
    }

    pub fn default_family(&self) -> String {
        PREFERRED.iter().find_map(|p| self.find(p)).cloned().unwrap_or_default()
    }

    /// Faces for a family; falls back to egui's monospace font until it is installed.
    pub fn faces(&mut self, family: Option<&str>) -> Faces {
        let family = family
            .and_then(|f| self.find(f))
            .cloned()
            .unwrap_or_else(|| self.default_family());
        let ready = self.ready.contains(&family);
        self.wanted.insert(family.clone());
        if !ready {
            let mono = FontFamily::Monospace;
            return Faces { regular: mono.clone(), bold: mono.clone(), wide: mono };
        }
        let named = |role: &str| FontFamily::Name(format!("{role}:{family}").into());
        Faces { regular: named("regular"), bold: named("bold"), wide: named("wide") }
    }

    /// All of them once more, for a window that has none yet. (The same definitions again would change nothing.)
    pub fn anew(&mut self, ctx: &Context) {
        ctx.set_fonts(FontDefinitions::default());
        self.installed.clear();
    }

    /// Install newly wanted fonts. egui picks them up at the start of its next pass.
    pub fn sync(&mut self, ctx: &Context) {
        self.ready = self.installed.clone();
        if self.wanted == self.installed {
            return;
        }
        let mut defs = FontDefinitions::default();
        let mut add = |name: &str, data: Option<FontData>| {
            data.map(|d| defs.font_data.insert(name.to_owned(), Arc::new(d))).is_some()
        };
        add("nerd", Some(FontData::from_static(NERD_SYMBOLS)));
        let emoji_family = if cfg!(windows) {
            "Segoe UI Emoji"
        } else if cfg!(target_os = "macos") {
            "Apple Color Emoji"
        } else {
            "Noto Color Emoji"
        };
        let has_emoji = add("emoji", self.face(emoji_family, false));
        let has_symbols = add("symbols", self.face("Segoe UI Symbol", false));
        let mut bound = Vec::new();
        for family in self.wanted.clone() {
            let regular = format!("face:{family}");
            let bold = format!("face-bold:{family}");
            let has_regular = add(&regular, self.face(&family, false));
            let has_bold = add(&bold, self.face(&family, true));
            bound.push((family, has_regular.then_some(regular), has_bold.then_some(bold)));
        }

        let nerd = Some("nerd".to_owned());
        let emoji = has_emoji.then(|| "emoji".to_owned());
        let symbols = has_symbols.then(|| "symbols".to_owned());
        let defaults = defs.families[&FontFamily::Monospace].clone();
        let mut bind = |name: FontFamily, chain: Vec<Option<String>>| {
            let fonts = chain.into_iter().flatten().chain(defaults.iter().cloned()).collect();
            defs.families.insert(name, fonts);
        };
        for (family, regular, bold) in bound {
            let name = |role: &str| FontFamily::Name(format!("{role}:{family}").into());
            let bold = bold.or_else(|| regular.clone());
            let text = [nerd.clone(), symbols.clone(), emoji.clone()];
            bind(name("regular"), [vec![regular.clone()], text.to_vec()].concat());
            bind(name("bold"), [vec![bold], text.to_vec()].concat());
            bind(name("wide"), vec![emoji.clone(), regular, nerd.clone(), symbols.clone()]);
        }
        // UI labels show terminal titles and icons too.
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            let chain = defs.families.entry(family).or_default();
            chain.push("nerd".into());
            chain.extend(symbols.clone());
        }
        ctx.set_fonts(defs);
        self.installed = self.wanted.clone();
        ctx.request_repaint();
    }

    fn face(&mut self, family: &str, bold: bool) -> Option<FontData> {
        if family.is_empty() {
            return None;
        }
        let key = format!("{family}:{bold}");
        if let Some(cached) = self.data.get(&key) {
            return cached.clone();
        }
        let weight = if bold { fontdb::Weight::BOLD } else { fontdb::Weight::NORMAL };
        let data = self
            .db
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name(family)],
                weight,
                ..Default::default()
            })
            // A lone variable font answers for every weight; the view asks it for wght 700.
            .and_then(|id| self.db.with_face_data(id, |d, i| (d.to_vec(), i)))
            .map(|(bytes, index)| FontData { index, ..FontData::from_owned(bytes) });
        self.data.insert(key, data.clone());
        data
    }
}
