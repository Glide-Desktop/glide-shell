use std::cell::{OnceCell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use glide_shell::field::TextField;
use glide_theme::Color;

pub const LIMIT: usize = 100;
pub const BUDGET: usize = 96 * 1024 * 1024;
const SEARCHED: usize = 64 * 1024;
pub const PLAIN: &str = "text/plain";
pub const HTML: &str = "text/html";

pub type Offers = Arc<[(String, Vec<u8>)]>;

#[must_use]
pub fn offer<'a>(offers: &'a [(String, Vec<u8>)], mime: &str) -> Option<&'a [u8]> {
    offers.iter().find(|(name, _)| name == mime).map(|(_, bytes)| bytes.as_slice())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub size: (u32, u32),
    pub shown: (i32, i32),
    pub pixels: Vec<u8>,
    pub(super) thumb: RefCell<Option<Box<Thumb>>>,
}

type Thumb = ((i32, i32), Vec<u8>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: PathBuf,
    pub size: Option<u64>,
}

impl File {
    #[must_use]
    pub fn name(&self) -> String {
        self.path.file_name().unwrap_or(self.path.as_os_str()).to_string_lossy().into_owned()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Text,
    Link,
    Colour(Color),
    Image(Picture),
    Files(Vec<File>),
}

#[derive(Debug)]
pub struct Opened(pub PathBuf);

impl Drop for Opened {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub struct Record {
    pub id: u64,
    pub kind: Kind,
    pub title: String,
    pub offers: Offers,
    pub app: String,
    pub source: String,
    pub mono: bool,
    pub pinned: bool,
    pub at: u64,
    pub opened: Option<Opened>,
    pub lowered: OnceCell<Box<str>>,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Record({}, {} bytes)", self.id, self.weight())
    }
}

impl Record {
    #[must_use]
    pub fn text(&self) -> &str {
        offer(&self.offers, PLAIN).and_then(|bytes| std::str::from_utf8(bytes).ok()).unwrap_or_default()
    }

    #[must_use]
    pub fn formatted(&self) -> bool {
        self.kind == Kind::Text && offer(&self.offers, HTML).is_some()
    }

    fn weight(&self) -> usize {
        let pixels = if let Kind::Image(picture) = &self.kind { picture.pixels.len() } else { 0 };
        let lowered = self.lowered.get().map_or(0, |text| text.len());
        self.offers.iter().map(|(_, bytes)| bytes.len()).sum::<usize>() + pixels + lowered
    }

    fn same(&self, other: &Self) -> bool {
        self.offers.first() == other.offers.first()
    }

    fn matches(&self, query: &str) -> bool {
        let lowered = self.lowered.get_or_init(|| {
            let text = self.text();
            [&self.title, &self.source, &text[..text.floor_char_boundary(SEARCHED)]].join("\0").to_lowercase().into()
        });
        lowered.contains(query)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Filter {
    #[default]
    All,
    Text,
    Links,
    Images,
    Files,
}

impl Filter {
    pub const ALL: [Self; 5] = [Self::All, Self::Text, Self::Links, Self::Images, Self::Files];

    const fn takes(self, kind: &Kind) -> bool {
        match self {
            Self::All => true,
            Self::Text => matches!(kind, Kind::Text | Kind::Colour(_)),
            Self::Links => matches!(kind, Kind::Link),
            Self::Images => matches!(kind, Kind::Image(_)),
            Self::Files => matches!(kind, Kind::Files(_)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Control {
    Toggle,
    Field,
    Wipe,
    Filter(Filter),
    Row(u16),
    Pin(u16),
    Drop(u16),
    Pause,
    Clear,
    Keep,
    Erase,
    Copy,
    Also,
}

// Independent on/off states of the panel.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default)]
pub struct History {
    records: Vec<Record>,
    shown: Vec<usize>,
    next_id: u64,
    pub field: TextField,
    pub filter: Filter,
    pub selected: usize,
    pub peek: bool,
    pub asking: bool,
    pub paused: bool,
    pub copied: Option<Instant>,
    pub(super) scroll: f64,
    pub(super) room: i32,
    pub(super) card: Option<super::clipboard_view::Card>,
    pub(super) card_scroll: f64,
    pub(super) rev: u64,
}

impl History {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    #[must_use]
    pub fn shown(&self) -> impl ExactSizeIterator<Item = &Record> {
        self.shown.iter().map(|index| &self.records[*index])
    }

    pub fn pinned(&self) -> impl Iterator<Item = &Record> {
        self.records.iter().filter(|record| record.pinned)
    }

    #[must_use]
    pub fn loose(&self) -> usize {
        self.records.iter().filter(|record| !record.pinned).count()
    }

    #[must_use]
    pub fn at(&self, position: usize) -> Option<&Record> {
        self.shown().nth(position)
    }

    pub fn at_mut(&mut self, position: usize) -> Option<&mut Record> {
        let index = *self.shown.get(position)?;
        self.records.get_mut(index)
    }

    #[must_use]
    pub fn current(&self) -> Option<&Record> {
        self.at(self.selected)
    }

    #[must_use]
    pub fn query(&self) -> String {
        self.field.text().trim().to_lowercase()
    }

    pub fn open(&mut self) {
        self.field.clear();
        self.filter = Filter::All;
        self.peek = false;
        self.asking = false;
        self.scroll = 0.0;
        self.refresh(None);
        let pinned = self.pinned().count();
        self.selected = if pinned < self.shown.len() { pinned } else { 0 };
        self.reveal();
    }

    fn change<T>(&mut self, edit: impl FnOnce(&mut Self) -> T) -> T {
        let kept = self.current().map(|record| record.id);
        let done = edit(self);
        self.refresh(kept);
        done
    }

    fn refresh(&mut self, kept: Option<u64>) {
        let query = self.query();
        let fits = |record: &Record| self.filter.takes(&record.kind) && (query.is_empty() || record.matches(&query));
        let section = |pinned: bool| {
            self.records
                .iter()
                .enumerate()
                .filter(move |(_, record)| record.pinned == pinned && fits(record))
                .map(|(index, _)| index)
        };
        let shown: Vec<usize> = section(true).chain(section(false)).collect();
        self.shown = shown;
        let found = self.shown().position(|record| Some(record.id) == kept);
        self.selected = found.unwrap_or_else(|| self.selected.min(self.shown.len().saturating_sub(1)));
    }

    pub fn search(&mut self) {
        self.refresh(None);
        self.selected = 0;
        self.scroll = 0.0;
        self.asking = false;
    }

    pub fn add(&mut self, mut record: Record) {
        if let Some(index) = self.records.iter().position(|known| known.same(&record)) {
            if self.records[index].pinned {
                return;
            }
            self.change(|history| history.records.remove(index));
        }
        self.next_id += 1;
        record.id = self.next_id;
        self.change(|history| {
            history.records.insert(0, record);
            history.trim();
        });
    }

    pub fn restore(&mut self, pinned: Vec<Record>) {
        self.change(|history| {
            for mut record in pinned {
                history.records.retain(|known| !known.same(&record));
                history.next_id += 1;
                record.id = history.next_id;
                record.pinned = true;
                history.records.push(record);
            }
        });
    }

    fn trim(&mut self) {
        let (mut count, mut weight) = (0, 0);
        self.records.retain(|record| {
            if record.pinned {
                return true;
            }
            count += 1;
            weight += record.weight();
            count <= LIMIT && weight <= BUDGET
        });
    }

    pub fn used(&mut self, now: u64) {
        let Some(index) = self.shown.get(self.selected).copied() else {
            return;
        };
        if !self.records[index].pinned {
            self.change(|history| {
                let mut record = history.records.remove(index);
                record.at = now;
                history.records.insert(0, record);
            });
        }
    }

    pub fn toggle_pin(&mut self, position: usize) {
        self.change(|history| {
            if let Some(record) = history.at_mut(position) {
                record.pinned = !record.pinned;
                history.trim();
            }
        });
    }

    pub fn remove(&mut self, position: usize) -> bool {
        let Some(index) = self.shown.get(position).copied() else {
            return false;
        };
        self.change(|history| history.records.remove(index)).pinned
    }

    pub fn clear(&mut self) {
        self.change(|history| history.records.retain(|record| record.pinned));
        self.peek = false;
        self.asking = false;
        self.scroll = 0.0;
    }

    #[must_use]
    pub fn just_copied(&self) -> bool {
        self.copied.is_some_and(|until| until > glide_ui::clock::now())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub fn record(kind: Kind, text: &str) -> Record {
        Record {
            id: 0,
            kind,
            title: text.lines().next().unwrap_or_default().to_string(),
            offers: Arc::from(vec![(PLAIN.to_string(), text.as_bytes().to_vec())]),
            app: String::new(),
            source: "Files".into(),
            mono: false,
            pinned: false,
            at: 0,
            opened: None,
            lowered: OnceCell::new(),
        }
    }

    fn filled(texts: &[&str]) -> History {
        let mut history = History::default();
        for text in texts.iter().rev() {
            history.add(record(Kind::Text, text));
        }
        history
    }

    fn titles(history: &History) -> Vec<&str> {
        history.shown().map(|record| record.title.as_str()).collect()
    }

    #[test]
    fn copying_the_same_thing_again_moves_it_to_the_top() {
        let mut history = filled(&["a", "b", "c"]);
        history.add(record(Kind::Text, "c"));
        assert_eq!(titles(&history), ["c", "a", "b"]);
    }

    #[test]
    fn a_pinned_record_keeps_its_place_and_survives_clearing() {
        let mut history = filled(&["a", "b", "c"]);
        history.toggle_pin(2);
        assert_eq!(titles(&history), ["c", "a", "b"]);
        history.add(record(Kind::Text, "c"));
        assert_eq!(history.loose(), 2, "copying a pinned record adds nothing");
        history.clear();
        assert_eq!(titles(&history), ["c"]);
    }

    #[test]
    fn a_used_record_becomes_the_newest_one() {
        let mut history = filled(&["a", "b", "c"]);
        history.selected = 2;
        history.used(7);
        assert_eq!(titles(&history), ["c", "a", "b"]);
        assert_eq!(history.current().map(|record| record.at), Some(7));
    }

    #[test]
    fn the_oldest_loose_records_go_first() {
        let mut history = History::default();
        history.add(record(Kind::Text, "kept"));
        history.toggle_pin(0);
        for index in 0..=LIMIT {
            history.add(record(Kind::Text, &format!("n{index}")));
        }
        assert_eq!(history.shown().len(), LIMIT + 1);
        assert_eq!(titles(&history)[..2], ["kept", "n100"]);
        assert!(!titles(&history).contains(&"n0"));
    }

    #[test]
    fn heavy_records_leave_by_weight() {
        let mut history = History::default();
        for fill in 1..=4_u8 {
            let mut heavy = record(Kind::Text, "x");
            heavy.offers = Arc::from(vec![(PLAIN.to_string(), vec![fill; BUDGET / 3])]);
            history.add(heavy);
        }
        assert_eq!(history.loose(), 3);
    }

    #[test]
    fn a_search_reads_the_whole_text_and_the_filter_narrows_it() {
        let mut history = filled(&["first\nhidden Кошторис", "other"]);
        history.add(record(Kind::Link, "https://glide.example/кошторис"));
        history.field.insert_str("КОШТ");
        history.search();
        assert_eq!(titles(&history), ["https://glide.example/кошторис", "first"]);
        history.filter = Filter::Text;
        history.search();
        assert_eq!(titles(&history), ["first"]);
    }

    #[test]
    fn removing_a_record_selects_its_neighbour() {
        let mut history = filled(&["a", "b", "c"]);
        history.selected = 1;
        assert!(!history.remove(1), "it was not pinned");
        assert_eq!(history.current().map(|record| record.title.as_str()), Some("c"));
        history.remove(1);
        assert_eq!(history.current().map(|record| record.title.as_str()), Some("a"));
    }

    #[test]
    fn restored_pins_sit_with_the_records_copied_meanwhile() {
        let mut history = filled(&["new", "old"]);
        history.restore(vec![record(Kind::Text, "old")]);
        assert_eq!(titles(&history), ["old", "new"]);
        assert_eq!(history.pinned().count(), 1);
    }

    #[test]
    fn a_debug_print_never_shows_the_content() {
        let printed = format!("{:?}", filled(&["hunter2"]));
        assert!(!printed.contains("hunter2"), "{printed}");
    }
}
