//! Text handling between the streamed answer and the voice (`src/gamehail/tts.py`).

use std::{collections::BTreeMap, sync::LazyLock};

use regex::Regex;

static MARKUP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[*_`#>]|\[[^\]]*\]\([^)]*\)").expect("constant pattern"));

/// Remove what a voice should not read: `*`, `_`, backticks, `#`, `>` and whole markdown
/// links `[text](url)`; then trim. Python: `_MARKUP = r"[*_`#>]|\[[^\]]*\]\([^)]*\)"`.
pub fn strip_markup(text: &str) -> String {
    MARKUP.replace_all(text, "").trim().to_owned()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Swap written names for spoken ones: `aUEC` -> `Ay U E C`.
///
/// Whole words only (not preceded or followed by a word character), case-sensitive, and
/// the longest entry first so `Nyx III` is not read as `Nyx I` plus leftovers. An empty
/// table returns the text unchanged.
pub fn respell(text: &str, table: &BTreeMap<String, String>) -> String {
    let entries = table.iter().map(|(k, v)| (k.as_str(), v.as_str()));
    replace_words(text, entries, false)
}

/// [`respell`] with any entries, and in any case if `ignore_case`. One pass: what was put in is
/// not looked at again.
pub fn replace_words<'a>(
    text: &str,
    entries: impl Iterator<Item = (&'a str, &'a str)>,
    ignore_case: bool,
) -> String {
    let mut names: Vec<_> = entries.filter(|(name, _)| !name.is_empty()).collect();
    names.sort_by_key(|(name, _)| std::cmp::Reverse(name.chars().count()));

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut previous: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        let hit = names.iter().find_map(|(name, spoken)| {
            let after = after_prefix(rest, name, ignore_case)?;
            let whole =
                !previous.is_some_and(is_word) && !after.chars().next().is_some_and(is_word);
            whole.then_some((spoken, after))
        });
        if let Some((spoken, after)) = hit {
            out.push_str(spoken);
            previous = rest[..rest.len() - after.len()].chars().next_back();
            rest = after;
        } else {
            out.push(c);
            previous = Some(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn after_prefix<'t>(text: &'t str, prefix: &str, ignore_case: bool) -> Option<&'t str> {
    if !ignore_case {
        return text.strip_prefix(prefix);
    }
    let mut rest = text.chars();
    let same = |p: char| {
        rest.next()
            .is_some_and(|t| t == p || t.to_lowercase().eq(p.to_lowercase()))
    };
    let found = prefix.chars().all(same);
    found.then_some(rest.as_str())
}

/// Cuts a stream of text chunks into sentences as they complete.
///
/// A sentence ends at whitespace that follows one of `. ! ? ; :`, or at a run of newlines
/// (Python: `_SENTENCE_END = r"(?<=[.!?;:])\s+|\n+"`). The terminator stays with the
/// sentence; each sentence is passed through [`strip_markup`] and dropped if that leaves
/// nothing.
#[derive(Debug, Default)]
pub struct SentenceSplitter {
    buffer: String,
}

/// The byte offset just past the first sentence end, if there is one.
fn sentence_end(text: &str) -> Option<usize> {
    let mut previous = None;
    for (at, c) in text.char_indices() {
        let run_ends = |keep: fn(char) -> bool| {
            text[at..]
                .find(|c| !keep(c))
                .map_or(text.len(), |length| at + length)
        };
        if c.is_whitespace() && matches!(previous, Some('.' | '!' | '?' | ';' | ':')) {
            return Some(run_ends(char::is_whitespace));
        }
        if c == '\n' {
            return Some(run_ends(|c| c == '\n'));
        }
        previous = Some(c);
    }
    None
}

impl SentenceSplitter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a chunk and return every sentence it completed, in order.
    pub fn feed(&mut self, chunk: &str) -> Vec<String> {
        self.buffer.push_str(chunk);
        let mut sentences = Vec::new();
        while let Some(end) = sentence_end(&self.buffer) {
            let sentence = strip_markup(&self.buffer[..end]);
            self.buffer.drain(..end);
            if !sentence.is_empty() {
                sentences.push(sentence);
            }
        }
        sentences
    }

    /// The unfinished tail, stripped, if any; the buffer is emptied.
    pub fn flush(&mut self) -> Option<String> {
        let tail = strip_markup(&std::mem::take(&mut self.buffer));
        (!tail.is_empty()).then_some(tail)
    }

    /// Forget everything buffered (cancel, or a new answer starting).
    pub fn clear(&mut self) {
        self.buffer.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
        entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn respell_whole_words_longest_first() {
        let names = table(&[
            ("aUEC", "Ay U E C"),
            ("Nyx I", "Nyx One"),
            ("Nyx III", "Nyx Three"),
        ]);
        assert_eq!(
            respell("7,029 aUEC on Nyx III, not Nyx I.", &names),
            "7,029 Ay U E C on Nyx Three, not Nyx One."
        );
        assert_eq!(respell("Nyx Is big", &names), "Nyx Is big");
        assert_eq!(respell("xaUEC auec", &names), "xaUEC auec");
        assert_eq!(respell("same", &BTreeMap::new()), "same");
    }

    #[test]
    fn markup_and_links_are_not_read_out() {
        assert_eq!(
            strip_markup(" **Bold** `code` # > [text](https://x.y) end "),
            "Bold code    end"
        );
        assert_eq!(strip_markup("[not a link]"), "[not a link]");
    }

    #[test]
    fn sentences_come_out_as_they_complete() {
        let mut splitter = SentenceSplitter::new();
        assert!(splitter.feed("Laranite sells for 7.5").is_empty());
        assert_eq!(splitter.feed("k. Next"), ["Laranite sells for 7.5k."]);
        assert_eq!(
            splitter.feed(": two\n\n*\nthree; "),
            ["Next:", "two", "three;"]
        );
        assert_eq!(splitter.flush(), None);
        assert!(splitter.feed("tail_").is_empty());
        assert_eq!(splitter.flush().as_deref(), Some("tail"));
        assert_eq!(splitter.flush(), None);
    }

    #[test]
    fn chunk_borders_do_not_matter() {
        let text = "One is é. Two!  Three?\nFour: five";
        let whole = SentenceSplitter::new().feed(text);
        let mut splitter = SentenceSplitter::new();
        let mut split = Vec::new();
        for c in text.chars() {
            split.extend(splitter.feed(&c.to_string()));
        }
        assert_eq!(whole, split);
        assert_eq!(whole, ["One is é.", "Two!", "Three?", "Four:"]);
    }
}
