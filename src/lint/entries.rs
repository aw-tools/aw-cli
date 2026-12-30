//! Entries and supersession marks in a binding artefact's body, in the form
//! the `supersession-marks` proposal's fixtures fix.
//!
//! An entry is an item of a numbered list at the top level of the body, or a
//! level-two heading there whose text opens with a number, a full stop and
//! white space; such a heading is written `##`, with no closing sequence of
//! `#`. Where a body holds a heading entry, no list item in it is an entry. An
//! entry holds everything after its number and full stop up to whichever comes
//! first: the next entry, a top-level heading, a top-level thematic break, or
//! the end of the body; a heading of level three or more does not end a heading
//! entry. Each entry is identified by the number written before it. A mark is
//! `**Supersedes:**` or `**Superseded by:**`, then entry numbers separated by
//! commas and ending in a full stop. A legacy note is `SUPERSEDED by`, then
//! entry numbers separated by commas and any full stop directly after the last.
//! Any run of white space, line breaks included, may separate the words of a
//! mark or a legacy note, and either may begin or end inside a word, what is
//! left of that word staying a word. Code spans and code blocks, fenced or
//! indented, hide marks and notes; their words stay.

use std::ops::Range;

/// What a body records: its entries, and the words outside them.
pub struct Body<'a> {
    /// Every entry, in the order written, a repeated number kept.
    pub entries: Vec<Entry<'a>>,
    /// The words outside any entry, in order.
    pub outside: Vec<&'a str>,
}

pub struct Entry<'a> {
    pub number: u64,
    /// Its number as written, with the full stop after it.
    pub marker: &'a str,
    /// How many words outside entries come before it.
    pub preceded: usize,
    /// The words after its number, its marks and legacy notes left out.
    pub words: Vec<&'a str>,
    /// The entries its supersedes marks name.
    pub supersedes: Vec<u64>,
    /// The entries its superseded-by marks name.
    pub superseded_by: Vec<u64>,
    /// The entries its legacy notes name. Only clause 3.10 reads them, which
    /// lets a superseded-by mark or a legacy note keep an entry named: a note
    /// is not a superseded-by mark, so clauses 3.11 and 3.12 never see it.
    pub noted: Vec<u64>,
    /// The date its title carries.
    pub date: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Label {
    Supersedes,
    SupersededBy,
    Note,
}

/// Each label's words; the first may end a longer word.
const LABELS: [(Label, &[&str]); 3] = [
    (Label::Supersedes, &["**Supersedes:**"]),
    (Label::SupersededBy, &["**Superseded", "by:**"]),
    (Label::Note, &["SUPERSEDED", "by"]),
];

/// An entry being read: its number, its marker, the words outside entries
/// before it, and the byte range of each of its lines in the body with whether
/// the line is in a fenced or indented code block.
type Lines<'a> = (u64, &'a str, usize, Vec<(Range<usize>, bool)>);

impl<'a> Body<'a> {
    /// The words of the body in the order written, each entry's marker
    /// included and its marks and legacy notes left out.
    pub fn content(&self) -> Vec<&'a str> {
        let mut words = Vec::new();
        let mut from = 0;
        for entry in &self.entries {
            words.extend(&self.outside[from..entry.preceded]);
            words.push(entry.marker);
            words.extend(&entry.words);
            from = entry.preceded;
        }
        words.extend(&self.outside[from..]);
        words
    }
}

pub fn parse(body: &str) -> Body<'_> {
    let (mut entries, mut outside, met) = read(body, false);
    if met {
        (entries, outside, _) = read(body, true);
    }
    Body {
        entries: entries
            .into_iter()
            .map(|(number, marker, preceded, lines)| {
                read_entry(body, (number, marker, preceded), &lines, met)
            })
            .collect(),
        outside,
    }
}

/// The body's entries and the words outside them, with its numbered list items
/// as entries, or its headings when `headings`, and whether a heading entry's
/// line was met at the top level. Both readings track the same top-level
/// containers, so a line is at the top level in one exactly when it is in the
/// other.
fn read(body: &str, headings: bool) -> (Vec<Lines<'_>>, Vec<&str>, bool) {
    let mut entries: Vec<Lines> = Vec::new();
    let mut outside = Vec::new();
    // The column the content of the top-level numbered list item being read
    // starts at, and whether CommonMark still has that item open: a non-blank
    // line indented short of its content that does not lazily continue a
    // paragraph closes it, while the entry runs on.
    let mut item: Option<usize> = None;
    let mut inside = false;
    // Whether a heading entry is being read.
    let mut headed = false;
    let mut met = false;
    // Whether the lines read go to the last entry.
    let open = |item: Option<usize>, headed: bool| if headings { headed } else { item.is_some() };
    let mut flow = Flow::default();
    // The fence open: its character, its length and the column the content of
    // the container it opens in starts at.
    let mut fence: Option<(u8, usize, usize)> = None;
    let mut offset = 0;
    for raw in body.split_inclusive('\n') {
        let start = offset;
        offset += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let mut text = line;
        let (indent, rest) = indentation(line, 0);
        // The text a fence could open: a list item's content on its first line.
        let mut inner = rest;
        let blank = line.trim().is_empty();
        let nested = flow.bullet.is_some_and(|column| indent >= column);
        // A fence takes no lazy lines, so a line indented short of the content
        // of the list item it is in closes it and is read as written.
        if fence.is_some_and(|(_, _, host)| !blank && indent < host) {
            fence = None;
        }
        let contained = inside && item.is_some_and(|column| indent >= column);
        let outer = item
            .filter(|_| contained)
            .or(flow.bullet.filter(|_| nested));
        let base = flow.base(indent, outer);
        let lazy = flow.paragraph && !interrupts(rest, indent, base);
        inside &= item.is_some_and(|column| blank || indent >= column || lazy);
        let mut in_block = fence.is_some();
        if let Some((byte, length, _)) = fence {
            if closes(line, (byte, length)) {
                fence = None;
            }
        } else if blank {
            flow.blank();
        } else {
            let mut numbered = false;
            if let Some(at) = flow
                .top
                .filter(|_| flow.paragraph && indent <= 3 && underline(rest))
            {
                if let Some((_, _, _, lines)) = entries.last_mut().filter(|_| open(item, headed)) {
                    let text = lines.drain(at..).map(|(range, _)| &body[range]);
                    outside.extend(text.flat_map(str::split_whitespace));
                }
                item = None;
                headed = false;
            } else if !contained && indent <= 3 && (heading(rest) || thematic(rest)) {
                item = None;
                // A deeper heading inside a heading entry is its own.
                if !nested && level(rest) <= 2 {
                    headed = false;
                }
                if let Some((number, written, after)) = heading_entry(rest).filter(|_| !nested) {
                    met = true;
                    if headings {
                        entries.push((number, written, outside.len(), Vec::new()));
                        headed = true;
                        text = after;
                    }
                }
            } else if !contained && !nested {
                // Only a non-empty item numbered 1 may interrupt a paragraph
                // that is a direct child of the document; where the line falls
                // out of an item, a bullet or a block quote, any item may open.
                let opened = marker(rest, indent, 0).filter(|(number, after, _)| {
                    !flow.prose || (*number == 1 && !after.trim().is_empty())
                });
                if let Some((number, after, column)) = opened {
                    if !headings {
                        let written = &rest[..rest.len() - after.len()];
                        entries.push((number, written, outside.len(), Vec::new()));
                        text = after;
                    }
                    item = Some(column);
                    inside = true;
                    inner = after;
                    numbered = true;
                }
            }
            let host = item.filter(|_| numbered).unwrap_or(base);
            let origin = indent + rest.len() - inner.len();
            let lines = entries.last().map_or(0, |(_, _, _, lines)| lines.len());
            fence = flow.step(
                (rest, indent, base),
                (contained, nested, numbered),
                (lazy, item.is_some() || headed),
                (inner, origin, host),
                lines,
            );
            in_block = fence.is_some() || flow.code;
        }
        match entries.last_mut().filter(|_| open(item, headed)) {
            Some((_, _, _, lines)) => {
                let from = start + line.len() - text.len();
                lines.push((from..start + line.len(), in_block));
            }
            None => outside.extend(text.split_whitespace()),
        }
    }
    (entries, outside, met)
}

/// What the lines read so far leave open for the next line.
#[derive(Default)]
struct Flow {
    /// Whether a paragraph is open.
    paragraph: bool,
    /// Whether the last line `step` read is in an indented code block.
    code: bool,
    /// Whether the open paragraph is a direct child of the document: opened
    /// at an indent of at most three outside any item, bullet or block quote,
    /// however it has been continued since.
    prose: bool,
    /// While a list item or an entry is being read, the index, among the lines
    /// of the last entry, of the first line of a paragraph opened at the top
    /// level: a setext heading's text, if an underline follows.
    top: Option<usize>,
    /// The column the content of the bullet open outside any list item's
    /// content starts at.
    bullet: Option<usize>,
    /// The column of that bullet while it is empty so far.
    empty: Option<usize>,
    /// The columns the content of the list items open inside the top-level
    /// item or bullet starts at, innermost last.
    nest: Vec<usize>,
}

impl Flow {
    /// A blank line ends the paragraph; the bullet stays open.
    fn blank(&mut self) {
        // An item opening with a blank line ends at the next one.
        if self.empty.take().is_some() {
            self.bullet = None;
        }
        self.paragraph = false;
        self.prose = false;
        self.top = None;
    }

    /// The column the content of the innermost open container a line at
    /// `indent` lands in starts at: `outer` is that column for the top-level
    /// item or bullet the line is in, if any.
    fn base(&self, indent: usize, outer: Option<usize>) -> usize {
        outer.map_or(0, |outer| {
            let inner = self.nest.iter().rev().find(|column| **column <= indent);
            inner.map_or(outer, |column| *column)
        })
    }

    /// Reads a non-blank line, its indentation `indent` removed from `text`,
    /// landing in the container whose content starts at `base`: `lazy` is
    /// whether it continues a paragraph lazily, `entered` whether an item or a
    /// heading entry is being read, `inner` the text a fence could open, from
    /// column `origin`, `host` the column the content of the list item that
    /// fence would be in starts at, and `lines` how many lines the last entry
    /// holds. Returns the fence the line opens: its character, its length and
    /// that column.
    fn step(
        &mut self,
        (text, indent, base): (&str, usize, usize),
        (contained, nested, numbered): (bool, bool, bool),
        (lazy, entered): (bool, bool),
        (inner, origin, host): (&str, usize, usize),
        lines: usize,
    ) -> Option<(u8, usize, usize)> {
        let continues = self.paragraph;
        let relative = indent - base;
        // Indented code takes no lazy lines, so it is no paragraph.
        let code = !continues && relative >= 4;
        let depth = self.nest.len();
        // A lazy line keeps every container open.
        if !lazy {
            if contained || nested {
                self.nest.retain(|column| *column <= indent);
            } else {
                self.nest.clear();
            }
        }
        // A nested item interrupting the paragraph of the container it opens
        // in must be non-empty, and numbered 1 if ordered.
        let interrupting = continues && self.nest.len() == depth;
        let opened = if (contained || nested) && !code && !thematic(text) {
            let bullet = bullet_column(text, indent, base)
                .filter(|_| !interrupting || !text[1..].trim().is_empty())
                .map(|column| (&text[1..], column));
            let item = marker(text, indent, base)
                .filter(|(number, after, _)| {
                    !interrupting || (*number == 1 && !after.trim().is_empty())
                })
                .map(|(_, after, column)| (after, column));
            bullet.or(item)
        } else {
            None
        };
        let bullet = if contained || nested {
            None
        } else {
            bullet_column(text, indent, 0)
        };
        // An empty bullet cannot interrupt a paragraph that is a direct child
        // of the document, so it is that paragraph's text.
        let dash = continues && self.prose && bullet.is_some_and(|_| text[1..].trim().is_empty());
        let bullet = bullet.filter(|_| !dash);
        let first = opened.or(bullet.map(|column| (&text[1..], column)));
        let marked = numbered || first.is_some();
        let (inner, origin, host) = first.map_or((inner, origin, host), |(after, column)| {
            (after, indent + text.len() - after.len(), column)
        });
        // A list item's first line may open a fence in it; content four or
        // more columns past the item's content column is indented code, not a
        // fence or a paragraph.
        let content = indentation(inner, origin);
        let fence = opens(inner)
            .filter(|_| content.0 <= host + 3)
            .map(|(byte, length)| (byte, length, host));
        let code = code || (marked && !content.1.is_empty() && content.0 >= host + 4);
        self.code = code;
        // A setext underline cannot be a lazy line: the line indented short of
        // the content of the container the open paragraph is in.
        let stray = lazy
            && !self.prose
            && self
                .nest
                .last()
                .map_or(!contained && !nested, |column| indent < *column);
        self.paragraph = fence.is_none()
            && !code
            && !(marked && content.1.is_empty())
            && !(relative <= 3
                && (heading(text) || thematic(text) || (continues && !stray && underline(text))));
        let plain = self.paragraph && !numbered && (dash || relative > 3 || !block(text));
        self.prose = plain
            && if continues {
                self.prose
            } else {
                !contained && !nested && indent <= 3
            };
        self.top = match plain && entered {
            true if continues => self.top,
            true => (!contained && !nested && indent <= 3).then_some(lines),
            false => None,
        };
        self.bullet = match bullet {
            _ if nested => self.bullet,
            // A thematic break of bullet characters is no bullet.
            Some(column) if !thematic(text) => Some(column),
            // A lazy line continues the bullet's paragraph, so the bullet stays
            // open.
            _ if continues && plain => self.bullet,
            _ => None,
        };
        self.empty = bullet.filter(|_| text[1..].trim().is_empty());
        self.nest.extend(opened.map(|(_, column)| column));
        fence
    }
}

/// The column the white space opening `text` reaches from column `from`, tabs
/// stopping every four columns, and the text after it.
fn indentation(text: &str, from: usize) -> (usize, &str) {
    let mut column = from;
    for (index, byte) in text.bytes().enumerate() {
        match byte {
            b' ' => column += 1,
            b'\t' => column += 4 - column % 4,
            _ => return (column, &text[index..]),
        }
    }
    (column, "")
}

/// A list marker's number, the text after it, and the column the item's
/// content starts at, for a line at column `indent` whose indentation is
/// removed from `text`, inside content starting at column `base`.
fn marker(text: &str, indent: usize, base: usize) -> Option<(u64, &str, usize)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let rest = text[digits..].strip_prefix('.')?;
    if indent - base > 3
        || !(1..=9).contains(&digits)
        || !(rest.is_empty() || rest.starts_with([' ', '\t']))
    {
        return None;
    }
    let width = indent + digits + 1;
    let (column, content) = indentation(rest, width);
    // Content after five or more columns is indented code inside the item.
    let column = if content.is_empty() || column - width > 4 {
        width + 1
    } else {
        column
    };
    Some((text[..digits].parse().ok()?, rest, column))
}

/// The column a bullet's content starts at, for a line at column `indent`
/// whose indentation is removed from `text`, inside content starting at
/// column `base`.
fn bullet_column(text: &str, indent: usize, base: usize) -> Option<usize> {
    let rest = text.strip_prefix(['-', '*', '+'])?;
    if indent - base > 3 || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let width = indent + 1;
    let (column, content) = indentation(rest, width);
    Some(if content.is_empty() || column - width > 4 {
        width + 1
    } else {
        column
    })
}

/// Whether a line at column `indent`, its indentation removed from `text`,
/// inside content starting at column `base`, opens a block that interrupts a
/// paragraph rather than continuing it lazily.
fn interrupts(text: &str, indent: usize, base: usize) -> bool {
    indent - base <= 3
        && (heading(text)
            || thematic(text)
            || block(text)
            || opens(text).is_some()
            || marker(text, indent, base).is_some())
}

/// Whether a line, its indentation removed, opens a bullet or a block quote.
fn block(text: &str) -> bool {
    text.starts_with('>')
        || (text.starts_with(['-', '*', '+'])
            && (text.len() == 1 || text[1..].starts_with([' ', '\t'])))
}

fn thematic(text: &str) -> bool {
    let marks: Vec<u8> = text
        .bytes()
        .filter(|byte| !matches!(byte, b' ' | b'\t'))
        .collect();
    marks.len() >= 3 && b"-*_".contains(&marks[0]) && marks.iter().all(|byte| *byte == marks[0])
}

/// Whether a line, its indentation removed, can underline a setext heading.
fn underline(text: &str) -> bool {
    let text = text.trim_end();
    !text.is_empty() && (text.bytes().all(|b| b == b'=') || text.bytes().all(|b| b == b'-'))
}

fn heading(line: &str) -> bool {
    let hashes = level(line);
    let rest = &line[hashes..];
    (1..=6).contains(&hashes) && (rest.is_empty() || rest.starts_with([' ', '\t']))
}

/// How many `#` open a line, its indentation removed.
fn level(text: &str) -> usize {
    text.bytes().take_while(|byte| *byte == b'#').count()
}

/// A heading entry's number, the number as written with its full stop, and the
/// text after it, for a line whose indentation is removed: a level-two ATX
/// heading with no closing sequence of `#` whose text, trailing spaces, tabs
/// and carriage return stripped, opens with a number, a full stop and white
/// space.
fn heading_entry(text: &str) -> Option<(u64, &str, &str)> {
    let rest = text.strip_prefix("##")?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let content = rest.trim_start_matches([' ', '\t']);
    let trimmed = content.trim_end_matches([' ', '\t', '\r']);
    let closing = trimmed
        .bytes()
        .rev()
        .take_while(|byte| *byte == b'#')
        .count();
    if closing > 0 && trimmed[..trimmed.len() - closing].ends_with([' ', '\t']) {
        return None;
    }
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    let after = trimmed[digits..].strip_prefix('.')?;
    if digits == 0 || !after.starts_with(char::is_whitespace) {
        return None;
    }
    let number = trimmed[..digits].parse().ok()?;
    Some((number, &trimmed[..=digits], &content[digits + 1..]))
}

/// The fence a line opens: its character and length.
fn opens(text: &str) -> Option<(u8, usize)> {
    let text = text.trim_start();
    let byte = *text.as_bytes().first().filter(|b| b"`~".contains(b))?;
    let length = text.bytes().take_while(|b| *b == byte).count();
    (length >= 3 && (byte == b'~' || !text[length..].contains('`'))).then_some((byte, length))
}

fn closes(line: &str, (byte, length): (u8, usize)) -> bool {
    let line = line.trim_start();
    let run = line.bytes().take_while(|b| *b == byte).count();
    run >= length && line[run..].trim().is_empty()
}

/// An entry's words, marks and legacy notes, from its lines, the first of
/// which is its heading when `heading`.
fn read_entry<'a>(
    body: &'a str,
    (number, marker, preceded): (u64, &'a str, usize),
    lines: &[(Range<usize>, bool)],
    heading: bool,
) -> Entry<'a> {
    // The byte ranges in `body` of each word, and of each code span and
    // code-block line.
    let mut words = Vec::new();
    let mut code = Vec::new();
    let mut paragraph: Option<Range<usize>> = None;
    for (index, (range, in_block)) in lines.iter().enumerate() {
        words.extend(split(body, range.clone()));
        if *in_block || body[range.clone()].trim().is_empty() {
            code.extend(
                paragraph
                    .take()
                    .into_iter()
                    .flat_map(|open| spans(body, open)),
            );
            if *in_block {
                code.push(range.clone());
            }
        } else {
            paragraph = Some(paragraph.map_or(range.clone(), |open| open.start..range.end));
        }
        // An ATX heading is a block of its own, so its code spans close with
        // it rather than pairing into the paragraph below.
        if heading && index == 0 {
            code.extend(
                paragraph
                    .take()
                    .into_iter()
                    .flat_map(|open| spans(body, open)),
            );
        }
    }
    code.extend(paragraph.into_iter().flat_map(|open| spans(body, open)));
    let plain = |range: Range<usize>| {
        !code
            .iter()
            .any(|span| span.start < range.end && range.start < span.end)
    };

    let mut entry = Entry {
        number,
        marker,
        preceded,
        words: Vec::new(),
        supersedes: Vec::new(),
        superseded_by: Vec::new(),
        noted: Vec::new(),
        date: None,
    };
    let mut index = 0;
    while index < words.len() {
        let found = mark(body, &words[index..]).filter(|(_, _, start, _, end)| plain(*start..*end));
        let Some((label, numbers, start, last, end)) = found else {
            entry.words.push(&body[words[index].clone()]);
            index += 1;
            continue;
        };
        if words[index].start < start {
            entry.words.push(&body[words[index].start..start]);
        }
        match label {
            Label::Supersedes => entry.supersedes.extend(numbers),
            Label::SupersededBy => entry.superseded_by.extend(numbers),
            Label::Note => entry.noted.extend(numbers),
        }
        index += last;
        if end < words[index].end {
            words[index].start = end;
        } else {
            index += 1;
        }
    }
    entry.date = title_date(&entry.words.join(" ")).map(str::to_owned);
    entry
}

/// The first `YYYY-MM-DD` in the title of an entry's text, the bold run that
/// opens it.
fn title_date(text: &str) -> Option<&str> {
    let title = title(text)?;
    let at = title.as_bytes().windows(10).position(|window| {
        window.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
    })?;
    Some(&title[at..at + 10])
}

/// The bold run opening `text`, up to the first `**` outside code spans and
/// not preceded by white space. A `**` preceded by white space, met first,
/// opens a nested run and leaves no title.
fn title(text: &str) -> Option<&str> {
    text.strip_prefix("**")?;
    let code = code_spans(text);
    let mut index = 2;
    while index < text.len() {
        if let Some(span) = code.iter().find(|span| span.start == index) {
            index = span.end;
            continue;
        }
        if text.as_bytes()[index..].starts_with(b"**") {
            if text[..index].ends_with(char::is_whitespace) {
                return None;
            }
            return Some(&text[2..index]);
        }
        index += 1;
    }
    None
}

/// The mark or legacy note beginning in the first of `words`, given as byte
/// ranges in `body`: its label, the numbers it names, the byte it begins at,
/// and the index of the word it ends in with the byte it ends at.
fn mark(body: &str, words: &[Range<usize>]) -> Option<(Label, Vec<u64>, usize, usize, usize)> {
    LABELS.into_iter().find_map(|(label, parts)| {
        let before = body[words[0].clone()].strip_suffix(parts[0])?;
        let labelled = words
            .get(1..parts.len())?
            .iter()
            .zip(&parts[1..])
            .all(|(word, part)| body[word.clone()] == **part);
        if !labelled {
            return None;
        }
        let (numbers, last, end) = list(body, &words[parts.len()..], label == Label::Note)?;
        Some((
            label,
            numbers,
            words[0].start + before.len(),
            parts.len() + last,
            end,
        ))
    })
}

/// The numbers a list opening `words` names, the index of the word it ends in
/// and the byte it ends at: after the full stop that ends a mark's list, or
/// after a legacy note's last number and any full stop directly after it.
fn list(body: &str, words: &[Range<usize>], note: bool) -> Option<(Vec<u64>, usize, usize)> {
    let mut numbers: Vec<u64> = Vec::new();
    // Where a legacy note ends if no number follows.
    let mut last = None;
    'words: for (index, word) in words.iter().enumerate() {
        let mut at = word.start;
        loop {
            let digits = body[at..word.end]
                .bytes()
                .take_while(u8::is_ascii_digit)
                .count();
            if digits == 0 {
                break 'words;
            }
            numbers.push(body[at..at + digits].parse().ok()?);
            at += digits;
            last = Some((index, at));
            match body.as_bytes()[at..word.end].first() {
                Some(b'.') => return Some((numbers, index, at + 1)),
                Some(b',') if at + 1 == word.end => break,
                Some(b',') => at += 1,
                _ if note => break 'words,
                _ => return None,
            }
        }
    }
    last.filter(|_| note)
        .map(|(index, at)| (numbers, index, at))
}

/// The byte ranges of the words in `range` of `body`.
fn split(body: &str, range: Range<usize>) -> Vec<Range<usize>> {
    let mut words = Vec::new();
    let mut start = None;
    let text = &body[range.clone()];
    for (index, character) in text.char_indices().chain([(text.len(), ' ')]) {
        match (character.is_whitespace(), start) {
            (true, Some(from)) => {
                words.push(range.start + from..range.start + index);
                start = None;
            }
            (false, None) => start = Some(index),
            _ => {}
        }
    }
    words
}

/// The byte ranges in `body` of the code spans of the paragraph at `range`.
fn spans(body: &str, range: Range<usize>) -> Vec<Range<usize>> {
    code_spans(&body[range.clone()])
        .into_iter()
        .map(|span| range.start + span.start..range.start + span.end)
        .collect()
}

/// The byte ranges of a paragraph's code spans, their backticks included: a
/// run of backticks, its first not escaped, up to the next run of the same
/// length.
fn code_spans(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let run = |from: usize| bytes[from..].iter().take_while(|b| **b == b'`').count();
    let mut spans = Vec::new();
    let mut index = 0;
    let mut escaped = false;
    while index < bytes.len() {
        if bytes[index] != b'`' || escaped {
            escaped = bytes[index] == b'\\' && !escaped;
            index += 1;
            continue;
        }
        let length = run(index);
        let mut search = index + length;
        let mut end = None;
        while let Some(found) = bytes[search..].iter().position(|b| *b == b'`') {
            let at = search + found;
            let closing = run(at);
            if closing == length {
                end = Some(at + closing);
                break;
            }
            search = at + closing;
        }
        match end {
            Some(end) => {
                spans.push(index..end);
                index = end;
            }
            None => index += length,
        }
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbers(body: &Body) -> Vec<u64> {
        body.entries.iter().map(|entry| entry.number).collect()
    }

    #[test]
    fn text_before_the_first_entry_or_after_a_heading_is_outside_entries() {
        let body = parse(
            "# Register\n\nIntro text.\n\n1. **First.** One.\n\nA note between\nentries.\n\n\
             ## Later\n\nCoda.\n\n2. **Second.** Two.\n",
        );
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(
            body.entries[0].words,
            ["**First.**", "One.", "A", "note", "between", "entries."]
        );
        assert_eq!(
            body.outside,
            ["#", "Register", "Intro", "text.", "##", "Later", "Coda."]
        );
    }

    #[test]
    fn an_indented_numbered_line_stays_inside_its_entry() {
        let body = parse("1. Keep the registry. It is read by step\n   2. of the bootstrap.\n");
        assert_eq!(numbers(&body), [1]);
        assert_eq!(body.entries[0].words.last(), Some(&"bootstrap."));
    }

    #[test]
    fn indented_content_after_a_blank_line_stays_inside_its_entry() {
        let body = parse("1. Ruling.\n\n    1. A sub-item.\n    - A bullet.\n2. Next.\n");
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(
            body.entries[0].words,
            ["Ruling.", "1.", "A", "sub-item.", "-", "A", "bullet."]
        );
    }

    #[test]
    fn consecutive_entries_need_no_blank_line() {
        let body = parse("1. One.\n2. Two.\n3. Three.\n");
        assert_eq!(numbers(&body), [1, 2, 3]);
        assert_eq!(body.outside, [] as [&str; 0]);
    }

    #[test]
    fn a_heading_ends_an_entry() {
        let body = parse("1. One.\n## Later\n");
        assert_eq!(body.entries[0].words, ["One."]);
        assert_eq!(body.outside, ["##", "Later"]);
    }

    #[test]
    fn only_a_1_interrupts_a_paragraph_outside_entries() {
        let body = parse("Read by step\n2. of the bootstrap.\n");
        assert!(body.entries.is_empty());
        let body = parse("A list follows:\n1. One.\n");
        assert_eq!(numbers(&body), [1]);
        assert_eq!(body.outside, ["A", "list", "follows:"]);
    }

    #[test]
    fn a_repeated_number_is_kept_in_order() {
        let body = parse("1. One.\n2. Two.\n1. Again.\n");
        assert_eq!(numbers(&body), [1, 2, 1]);
    }

    #[test]
    fn marks_leave_the_words_and_name_their_entries() {
        let body = parse(
            "3. **Title (2026-10-17).** **Supersedes:** 1, 2. Ruling. **Superseded by:** 4.\n",
        );
        let entry = &body.entries[0];
        assert_eq!(entry.words, ["**Title", "(2026-10-17).**", "Ruling."]);
        assert_eq!(entry.supersedes, [1, 2]);
        assert_eq!(entry.superseded_by, [4]);
    }

    #[test]
    fn a_mark_wraps_across_lines_and_any_white_space() {
        let body = parse(
            "332. **A stamp.** **Superseded\n     by:**\t324,\n     330. **Supersedes:**\u{a0}5.\n",
        );
        let entry = &body.entries[0];
        assert_eq!(numbers(&body), [332]);
        assert_eq!(entry.superseded_by, [324, 330]);
        assert_eq!(entry.supersedes, [5]);
        assert_eq!(entry.words, ["**A", "stamp.**"]);
    }

    #[test]
    fn several_marks_of_one_kind_add_up() {
        let body = parse("9. **Supersedes:** 1. Text. **Supersedes:** 2, 3.\n");
        assert_eq!(body.entries[0].supersedes, [1, 2, 3]);
        assert_eq!(body.entries[0].words, ["Text."]);
    }

    #[test]
    fn a_label_without_a_number_list_is_prose() {
        for text in [
            "5. **Supersedes:** N; text.\n",
            "5. **Supersedes:** 1, text.\n",
            "5. **Supersedes:** 1\n",
            "5. **Supersedes decision** 1.\n",
        ] {
            let body = parse(text);
            let entry = &body.entries[0];
            assert!(entry.supersedes.is_empty(), "{text}");
            assert_eq!(entry.words.join(" "), text[3..].trim_end(), "{text}");
        }
    }

    #[test]
    fn a_label_outside_any_entry_is_prose() {
        let body = parse("Intro. **Supersedes:** 1.\n");
        assert!(body.entries.is_empty());
        assert_eq!(body.outside, ["Intro.", "**Supersedes:**", "1."]);
    }

    #[test]
    fn code_spans_hide_marks_and_keep_their_words() {
        let body = parse(
            "5. A newer entry carries `**Supersedes:** 3.` and the older\n   \
             `**Superseded\n   by:** 5.` stamp; ``a ` **Supersedes:** 1.`` too.\n",
        );
        let entry = &body.entries[0];
        assert_eq!(entry.supersedes, [] as [u64; 0]);
        assert_eq!(entry.superseded_by, [] as [u64; 0]);
        assert_eq!(entry.words.len(), 18);
    }

    #[test]
    fn an_unclosed_backtick_hides_nothing() {
        let body = parse("5. A stray ` then **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [3]);
    }

    #[test]
    fn a_fenced_block_hides_marks_and_keeps_its_words() {
        let body = parse(
            "5. Ruling:\n\n   ```text\n   2. **Supersedes:** 3.\n\n   7. not an entry\n   ```\n\n   \
             After. **Supersedes:** 4.\n6. Next.\n",
        );
        assert_eq!(numbers(&body), [5, 6]);
        let entry = &body.entries[0];
        assert_eq!(entry.supersedes, [4]);
        assert_eq!(
            entry.words,
            [
                "Ruling:",
                "```text",
                "2.",
                "**Supersedes:**",
                "3.",
                "7.",
                "not",
                "an",
                "entry",
                "```",
                "After."
            ]
        );
    }

    #[test]
    fn an_indented_code_block_in_a_list_entry_hides_marks_and_keeps_its_words() {
        let body =
            parse("1. Ruling.\n\n       **Supersedes:** 3.\n\n   After. **Supersedes:** 4.\n");
        let entry = &body.entries[0];
        assert_eq!(entry.supersedes, [4]);
        assert_eq!(entry.words, ["Ruling.", "**Supersedes:**", "3.", "After."]);
    }

    #[test]
    fn an_indented_code_block_in_a_heading_entry_hides_marks_and_keeps_its_words() {
        let body = parse("## 1. Ruling\n\n    **Supersedes:** 3.\n\nAfter. **Supersedes:** 4.\n");
        let entry = &body.entries[0];
        assert_eq!(entry.supersedes, [4]);
        assert_eq!(entry.words, ["Ruling", "**Supersedes:**", "3.", "After."]);
    }

    #[test]
    fn an_indented_code_block_hides_a_legacy_note() {
        let body = parse("1. Ruling.\n\n       SUPERSEDED by 3.\n");
        assert_eq!(body.entries[0].noted, [] as [u64; 0]);
        assert_eq!(body.entries[0].words, ["Ruling.", "SUPERSEDED", "by", "3."]);
    }

    #[test]
    fn a_deeply_indented_line_continuing_a_paragraph_is_paragraph_text() {
        let body = parse("1. Ruling\n         **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [3]);
        assert_eq!(body.entries[0].words, ["Ruling"]);
        let body = parse("## 1. Ruling\n\nText\n        **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [3]);
    }

    #[test]
    fn a_lazy_setext_underline_keeps_the_paragraph_open() {
        for underline in ["===", "--"] {
            let text = format!("1. a\n{underline}\n       **Supersedes:** 3.\n");
            let body = parse(&text);
            assert_eq!(body.entries[0].supersedes, [3], "{underline}");
        }
    }

    #[test]
    fn a_dash_after_an_item_paragraph_opens_a_bullet_whose_code_hides_a_mark() {
        let body = parse("1. a\n-\n       **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [] as [u64; 0]);
    }

    #[test]
    fn an_underline_inside_the_item_still_closes_the_paragraph() {
        let body = parse("1. a\n   ===\n       **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [] as [u64; 0]);
    }

    #[test]
    fn an_item_opening_with_a_blank_line_takes_indented_code() {
        for text in [
            "1.\n       **Supersedes:** 3.\n",
            "1. a\n   -\n         **Supersedes:** 3.\n",
        ] {
            let body = parse(text);
            assert!(body.entries[0].supersedes.is_empty(), "{text:?}");
            assert!(
                body.entries[0].words.contains(&"**Supersedes:**"),
                "{text:?}"
            );
        }
    }

    #[test]
    fn an_item_opening_with_a_blank_line_takes_a_paragraph_at_its_content_column() {
        let body = parse("1.\n   **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [3]);
    }

    #[test]
    fn code_on_an_items_first_line_hides_a_mark() {
        let body = parse("1.     **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [] as [u64; 0]);
    }

    #[test]
    fn code_in_a_nested_bullet_hides_a_mark() {
        let body = parse("1. a\n\n   - b\n\n           **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [] as [u64; 0]);
    }

    #[test]
    fn code_after_a_fence_closes_hides_a_mark() {
        let body = parse("1. a\n\n   ```\n   x\n   ```\n\n       **Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [] as [u64; 0]);
    }

    #[test]
    fn tab_indented_code_hides_a_mark() {
        let body = parse("1. a\n\n\t\t**Supersedes:** 3.\n");
        assert_eq!(body.entries[0].supersedes, [] as [u64; 0]);
    }

    #[test]
    fn content_after_an_empty_bullet_in_a_heading_entry_keeps_the_entry_open() {
        for text in [
            "## 1. a\n-\n  t\n===\n**Supersedes:** 9.\n",
            "## 1. a\n-\n  t\n  --\n**Supersedes:** 9.\n",
        ] {
            let body = parse(text);
            assert_eq!(body.entries[0].supersedes, [9], "{text:?}");
        }
    }

    #[test]
    fn an_indented_empty_bullet_line_keeps_a_paragraph_a_direct_child() {
        let body = parse("## 1. a\nt\n    -\n1.\n       **Supersedes:** 9.\n");
        assert_eq!(body.entries[0].supersedes, [9]);
    }

    #[test]
    fn a_blank_line_closes_an_empty_bullet_and_leaves_indented_code() {
        for text in [
            "1. a\n-\n\n    **Supersedes:** 9.\n",
            "## 1. a\n-\n\n    **Supersedes:** 9.\n",
        ] {
            let body = parse(text);
            assert!(body.entries[0].supersedes.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn a_line_opening_with_a_multibyte_character_opens_no_fence() {
        let body = parse("1. Ruling.\n   ✅ Implemented. **Supersedes:** 0.\n");
        assert_eq!(body.entries[0].supersedes, [0]);
    }

    #[test]
    fn a_comma_list_without_spaces_is_a_mark() {
        let body = parse(
            "1. Use TOML for the registry. **Superseded by:** 3.\n\
             2. Keep the registry in one file. **Superseded by:** 3.\n\
             3. Use one JSON file per kind. **Supersedes:** 1,2.\n",
        );
        let entry = &body.entries[2];
        assert_eq!(entry.supersedes, [1, 2]);
        assert_eq!(entry.words, ["Use", "one", "JSON", "file", "per", "kind."]);
        assert_eq!(
            parse("4. **Supersedes:** 1,2, 3.\n").entries[0].supersedes,
            [1, 2, 3]
        );
        for text in ["4. **Supersedes:** 1,,2.\n", "4. **Supersedes:** 1,.\n"] {
            assert!(parse(text).entries[0].supersedes.is_empty(), "{text}");
        }
    }

    #[test]
    fn a_bullet_quote_or_fence_at_column_0_under_an_entry_line_stays_inside_it() {
        for (block, words, superseded_by) in [
            (
                "- one file per kind",
                vec!["-", "one", "file", "per", "kind"],
                vec![],
            ),
            ("\n> **Superseded by:** 2.", vec![">"], vec![2_u64]),
            (
                "```\n**Superseded by:** 2.\n```",
                vec!["```", "**Superseded", "by:**", "2.", "```"],
                vec![],
            ),
        ] {
            let text = format!("1. Use TOML for the registry:\n{block}\n");
            let body = parse(&text);
            let entry = &body.entries[0];
            let mut expected = vec!["Use", "TOML", "for", "the", "registry:"];
            expected.extend(words);
            assert_eq!(entry.words, expected, "{block}");
            assert_eq!(entry.superseded_by, superseded_by, "{block}");
            assert!(body.outside.is_empty(), "{block}");
        }
    }

    #[test]
    fn a_heading_or_thematic_break_at_column_0_ends_the_entry() {
        for (block, outside) in [
            ("***", vec!["***"]),
            ("- - -", vec!["-", "-", "-"]),
            ("\n---\nCoda.", vec!["---", "Coda."]),
            ("\n# Later", vec!["#", "Later"]),
        ] {
            let text = format!("1. Use TOML for the registry:\n{block}\n");
            let body = parse(&text);
            assert_eq!(
                body.entries[0].words,
                ["Use", "TOML", "for", "the", "registry:"],
                "{block}"
            );
            assert_eq!(body.outside, outside, "{block}");
        }
    }

    #[test]
    fn an_unindented_line_continuing_the_entry_text_stays_inside_it() {
        let body = parse("1. Use TOML for the\nregistry.\n");
        assert_eq!(
            body.entries[0].words,
            ["Use", "TOML", "for", "the", "registry."]
        );
    }

    #[test]
    fn an_entry_may_be_indented_up_to_three_spaces() {
        for text in [
            "1. Use TOML. **Superseded by:** 2.\n 2. Use JSON. **Supersedes:** 1.\n",
            " 1. Use TOML. **Superseded by:** 2.\n 2. Use JSON. **Supersedes:** 1.\n",
            "   1. Use TOML. **Superseded by:** 2.\n2. Use JSON. **Supersedes:** 1.\n",
        ] {
            let body = parse(text);
            assert_eq!(numbers(&body), [1, 2], "{text}");
            assert_eq!(body.entries[0].superseded_by, [2], "{text}");
            assert_eq!(body.entries[1].supersedes, [1], "{text}");
        }
        assert!(parse("    1. Indented code.\n").entries.is_empty());
    }

    #[test]
    fn a_line_indented_short_of_a_fence_in_an_entry_closes_the_fence() {
        for text in [
            "1. Use TOML. **Superseded by:** 2.\n   ```\n   x\n2. Use JSON. **Supersedes:** 1.\n",
            "1. Use TOML. **Superseded by:** 2.\n\n   ```\n\n2. Use JSON. **Supersedes:** 1.\n",
        ] {
            let body = parse(text);
            assert_eq!(numbers(&body), [1, 2], "{text}");
            assert_eq!(body.entries[0].superseded_by, [2], "{text}");
            assert_eq!(body.entries[1].supersedes, [1], "{text}");
        }
        let body = parse("1. Use TOML.\n   ```\n   x\n**Superseded by:** 2.\n");
        assert_eq!(body.entries[0].superseded_by, [2]);
        assert_eq!(body.outside, [] as [&str; 0]);
    }

    #[test]
    fn a_top_level_setext_heading_ends_the_entry_before_its_text() {
        for underline in ["=====", "-----"] {
            let text = format!("1. Use TOML.\n\nNotes\n{underline}\n\nCoda.\n\n2. Use JSON.\n");
            let body = parse(&text);
            assert_eq!(numbers(&body), [1, 2], "{underline}");
            assert_eq!(body.entries[0].words, ["Use", "TOML."], "{underline}");
            assert_eq!(body.outside, ["Notes", underline, "Coda."], "{underline}");
        }
    }

    #[test]
    fn a_lazy_or_indented_line_is_no_setext_heading_text() {
        for text in [
            "1. Use TOML.\nNotes\n=====\n",
            "1. Use TOML.\n\n   Notes\n=====\n",
            "1. Use TOML.\n\n- Notes\n=====\n",
        ] {
            let body = parse(text);
            assert_eq!(body.entries[0].words.last(), Some(&"====="), "{text}");
            assert!(body.outside.is_empty(), "{text}");
        }
        let body = parse("1. Use TOML.\nNotes\n-----\n");
        assert_eq!(body.entries[0].words, ["Use", "TOML.", "Notes"]);
        assert_eq!(body.outside, ["-----"]);
    }

    #[test]
    fn content_runs_in_the_order_written_with_entry_numbers_and_without_marks() {
        let body = parse(
            "# Register\n\n1. **A.** Use TOML. **Superseded by:** 2.\n\n## Later\n\n\
             2. **B.** Use JSON. SUPERSEDED by 3.\n",
        );
        assert_eq!(
            body.content(),
            [
                "#", "Register", "1.", "**A.**", "Use", "TOML.", "##", "Later", "2.", "**B.**",
                "Use", "JSON."
            ]
        );
    }

    #[test]
    fn a_paragraph_indented_short_of_the_content_after_a_blank_line_stays_inside_the_entry() {
        for text in [
            "10. Ruling.\n\n   **Superseded by:** 12.\n",
            "10. Ruling.\n\n**Superseded by:** 12.\n",
        ] {
            let body = parse(text);
            assert_eq!(body.entries[0].superseded_by, [12], "{text}");
            assert!(body.outside.is_empty(), "{text}");
        }
    }

    #[test]
    fn a_heading_indented_up_to_three_spaces_after_a_closed_list_item_ends_the_entry() {
        for indent in ["", "  ", "   "] {
            let text = format!("1. First\n\nPara.\n\n{indent}## Section\n\nAfter.\n");
            let body = parse(&text);
            assert_eq!(body.entries[0].words, ["First", "Para."], "{text:?}");
            assert_eq!(body.outside, ["##", "Section", "After."], "{text:?}");
        }
    }

    #[test]
    fn a_heading_indented_in_an_open_list_item_stays_inside_it() {
        let body = parse("1. First\n\n   ## Section\n\nAfter.\n");
        assert_eq!(body.entries[0].words, ["First", "##", "Section", "After."]);
        assert_eq!(body.outside, [] as [&str; 0]);
    }

    #[test]
    fn a_heading_entry_indented_after_a_closed_list_item_opens_an_entry() {
        let body = parse(
            "## 1. First\n\nText.\n\n1. item\n2. item\n\nPara.\n\n   ## 2. Second\n\nBody.\n",
        );
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(
            body.entries[0].words,
            ["First", "Text.", "1.", "item", "2.", "item", "Para."]
        );
        assert_eq!(body.entries[1].words, ["Second", "Body."]);
    }

    #[test]
    fn a_thematic_break_indented_after_a_closed_list_item_ends_the_entry() {
        let body = parse("1. First\n\nPara.\n\n   ---\n\nAfter.\n");
        assert_eq!(body.entries[0].words, ["First", "Para."]);
        assert_eq!(body.outside, ["---", "After."]);
    }

    #[test]
    fn a_numbered_item_indented_after_a_closed_list_item_opens_an_entry() {
        let body = parse("1. First\n\nPara.\n\n   2. Second\n");
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(body.entries[0].words, ["First", "Para."]);
        assert_eq!(body.entries[1].words, ["Second"]);
    }

    #[test]
    fn a_numbered_line_after_a_closed_list_continues_its_paragraph() {
        let body = parse("1. First\n\nPara.\n2. Second\n");
        assert_eq!(numbers(&body), [1]);
        assert_eq!(body.entries[0].words, ["First", "Para.", "2.", "Second"]);
        assert_eq!(body.outside, [] as [&str; 0]);
    }

    #[test]
    fn a_numbered_line_after_a_block_quote_closing_the_item_opens_an_entry() {
        for text in ["1. First\n> q\n2. Second\n", "1. First\n\n> q\n2. Second\n"] {
            let body = parse(text);
            assert_eq!(numbers(&body), [1, 2], "{text:?}");
            assert_eq!(body.entries[1].words, ["Second"], "{text:?}");
        }
    }

    #[test]
    fn a_numbered_line_after_a_block_quote_outside_entries_opens_an_entry() {
        let body = parse("Intro\n> q\n2. x\n");
        assert_eq!(numbers(&body), [2]);
        assert_eq!(body.outside, ["Intro", ">", "q"]);
    }

    #[test]
    fn an_empty_item_does_not_interrupt_a_top_level_paragraph() {
        for text in ["Para.\n1.\n", "Para.\n1. \n"] {
            let body = parse(text);
            assert!(body.entries.is_empty(), "{text:?}");
            assert_eq!(body.outside, ["Para.", "1."], "{text:?}");
        }
    }

    #[test]
    fn an_indented_setext_heading_after_a_closed_item_ends_the_entry() {
        for underline in ["=====", "-----"] {
            let text = format!("1. Use TOML.\n\nPara.\n\n   Notes\n{underline}\n");
            let body = parse(&text);
            assert_eq!(
                body.entries[0].words,
                ["Use", "TOML.", "Para."],
                "{underline}"
            );
            assert_eq!(body.outside, ["Notes", underline], "{underline}");
        }
    }

    #[test]
    fn a_sibling_item_interrupts_the_paragraph_of_an_open_item() {
        let body = parse("1. Keep the registry. It is read by step\n2. of the bootstrap.\n");
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(body.entries[1].words, ["of", "the", "bootstrap."]);
    }

    #[test]
    fn a_numbered_line_after_a_lazily_continued_bullet_opens_an_entry() {
        let body = parse("- Do it\nlazily.\n2. Second\n");
        assert_eq!(numbers(&body), [2]);
        assert_eq!(body.outside, ["-", "Do", "it", "lazily."]);
    }

    #[test]
    fn a_numbered_line_after_a_closed_list_and_a_blank_line_opens_an_entry() {
        let body = parse("1. First\n\nPara.\n\n2. Second\n");
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(body.entries[0].words, ["First", "Para."]);
    }

    #[test]
    fn a_fence_opened_after_a_closed_list_item_keeps_lines_indented_short_of_it() {
        let body = parse("1. First\n\nPara.\n\n  ```\n**Superseded by:** 2.\n  ```\n\n2. Second\n");
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(body.entries[0].superseded_by, [] as [u64; 0]);
        assert_eq!(body.entries[1].words, ["Second"]);
    }

    #[test]
    fn indented_code_in_an_item_takes_no_lazy_line() {
        let body = parse("1. a\n\n       code\nlazy\n   ## H\n");
        assert_eq!(body.entries[0].words, ["a", "code", "lazy"]);
        assert_eq!(body.outside, ["##", "H"]);
    }

    #[test]
    fn a_paragraph_in_a_nested_bullet_takes_a_lazy_line() {
        let body = parse("1. a\n\n   - b\n\n       deep\nlazy\n   ## H\n");
        assert_eq!(
            body.entries[0].words,
            ["a", "-", "b", "deep", "lazy", "##", "H"]
        );
        assert_eq!(body.outside, [] as [&str; 0]);
    }

    #[test]
    fn a_numbered_line_after_indented_code_in_an_item_and_an_unindented_line_opens_no_entry() {
        let body = parse("1. a\n\n       code\nlazy\n2. b\n");
        assert_eq!(numbers(&body), [1]);
        assert_eq!(body.entries[0].words, ["a", "code", "lazy", "2.", "b"]);
    }

    #[test]
    fn indented_code_in_a_bullet_two_levels_deep_takes_no_lazy_line() {
        let body = parse("1. a\n\n   - b\n\n     - c\n\n           code\nlazy\n   ## H\n");
        assert_eq!(
            body.entries[0].words,
            ["a", "-", "b", "-", "c", "code", "lazy"]
        );
        assert_eq!(body.outside, ["##", "H"]);
    }

    #[test]
    fn a_numbered_line_after_indented_code_in_a_bullet_and_an_unindented_line_opens_no_entry() {
        let body = parse("- b\n\n      code\nlazy\n2. x\n");
        assert!(body.entries.is_empty());
        assert_eq!(body.outside, ["-", "b", "code", "lazy", "2.", "x"]);
    }

    #[test]
    fn a_fence_opener_indented_as_code_in_an_item_opens_no_fence() {
        let body = parse("1. a\n\n       ```\n   **Superseded by:** 2.\n");
        assert_eq!(body.entries[0].superseded_by, [2]);
        assert_eq!(body.entries[0].words, ["a", "```"]);
    }

    #[test]
    fn a_line_indented_short_of_a_nested_bullet_closes_the_fence_in_it() {
        let body = parse("1. a\n\n   - b\n\n     ```\n   **Superseded by:** 2.\n");
        assert_eq!(body.entries[0].superseded_by, [2]);
        assert_eq!(body.entries[0].words, ["a", "-", "b", "```"]);
    }

    #[test]
    fn a_paragraph_in_a_bullet_two_levels_deep_takes_a_lazy_line() {
        let body = parse("1. a\n\n   - b\n\n     - c\n\n          deep\nlazy\n   ## H\n");
        assert_eq!(
            body.entries[0].words,
            ["a", "-", "b", "-", "c", "deep", "lazy", "##", "H"]
        );
        assert_eq!(body.outside, [] as [&str; 0]);
    }

    #[test]
    fn a_lazy_line_keeps_a_nested_bullet_open_for_the_lines_after_it() {
        let body = parse("1. a\n\n   - b\nlazy\n\n       deep\nmore\n2. c\n");
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(body.entries[1].words, ["c"]);
    }

    #[test]
    fn a_lazy_line_keeps_a_bullet_nested_in_a_bullet_open_for_the_lines_after_it() {
        let body = parse("- b\n  - c\nlazy\n\n      deep\nmore\n2. x\n");
        assert_eq!(numbers(&body), [2]);
        assert_eq!(body.outside, ["-", "b", "-", "c", "lazy", "deep", "more"]);
    }

    #[test]
    fn a_fence_in_a_nested_bullet_kept_open_by_a_lazy_line_closes_with_the_bullet() {
        let body = parse("1. a\n\n   - b\nlazy\n\n     ```\n   **Superseded by:** 2.\n");
        assert_eq!(body.entries[0].superseded_by, [2]);
    }

    #[test]
    fn a_fence_opener_indented_past_three_in_an_item_paragraph_opens_no_fence() {
        let body = parse("1. a\n       ```\n   **Superseded by:** 2.\n");
        assert_eq!(body.entries[0].superseded_by, [2]);
        assert_eq!(body.entries[0].words, ["a", "```"]);
    }

    #[test]
    fn a_heading_at_the_content_column_of_a_wide_item_is_no_paragraph() {
        let body = parse("10. a\n\n    ## H\nlazy\n2. b\n");
        assert_eq!(numbers(&body), [10]);
        assert_eq!(body.entries[0].words, ["a", "##", "H", "lazy", "2.", "b"]);
    }

    #[test]
    fn a_heading_in_a_nested_bullet_is_no_paragraph() {
        let body = parse("1. a\n\n   - b\n\n     ## H\nlazy\n2. c\n");
        assert_eq!(numbers(&body), [1]);
    }

    #[test]
    fn a_setext_underline_in_a_nested_bullet_ends_its_paragraph() {
        let body = parse("1. a\n\n   - b\n     ---\nlazy\n2. c\n");
        assert_eq!(numbers(&body), [1]);
    }

    #[test]
    fn a_tab_after_a_nested_marker_expands_from_the_marker_s_column() {
        let body = parse("1. a\n\n   -\tb\n\n       x\nlazy\n2. c\n");
        assert_eq!(numbers(&body), [1]);
    }

    #[test]
    fn a_fence_on_a_nested_item_s_first_line_opens() {
        for text in [
            "1. a\n   - ```\n     **Superseded by:** 2.\n     ```\n",
            "1. a\n   1. ```\n      **Superseded by:** 2.\n      ```\n",
        ] {
            let body = parse(text);
            assert!(body.entries[0].superseded_by.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn a_fence_on_a_top_level_bullet_s_first_line_opens() {
        let body = parse("1. a\n\n- ```\n  **Superseded by:** 2.\n  ```\n");
        assert_eq!(body.entries[0].superseded_by, [] as [u64; 0]);
        assert_eq!(
            body.entries[0].words,
            ["a", "-", "```", "**Superseded", "by:**", "2.", "```"]
        );
    }

    #[test]
    fn a_fence_on_a_top_level_bullet_s_first_line_opens_in_a_heading_entry() {
        let body = parse("## 1. Title\n\n- ```\n  **Superseded by:** 2.\n  ```\n");
        assert_eq!(body.entries[0].superseded_by, [] as [u64; 0]);
        assert_eq!(
            body.entries[0].words,
            ["Title", "-", "```", "**Superseded", "by:**", "2.", "```"]
        );
    }

    #[test]
    fn a_thematic_break_of_bullet_characters_in_an_item_opens_no_nested_bullet() {
        for text in [
            "1. a\n\n   - - -\n\n       x\nlazy\n2. c\n",
            "1. a\n\n   * * *\n\n       x\nlazy\n2. c\n",
            "1. a\n   - - -\n\n       x\nlazy\n2. c\n",
        ] {
            let body = parse(text);
            assert_eq!(numbers(&body), [1], "{text:?}");
        }
    }

    #[test]
    fn a_fence_opener_five_or_more_columns_after_a_marker_is_indented_code() {
        for text in [
            "1. a\n\n-     ```\n  **Superseded by:** 2.\n",
            "1. a\n\n   -     ```\n     **Superseded by:** 2.\n",
            "1.     ```\n   **Superseded by:** 2.\n",
        ] {
            let body = parse(text);
            assert_eq!(body.entries[0].superseded_by, [2], "{text:?}");
        }
    }

    #[test]
    fn content_five_or_more_columns_after_a_marker_is_indented_code_and_takes_no_lazy_line() {
        for (text, entries) in [
            ("1. a\n\n   -     ```\nlazy\n2. c\n", vec![1]),
            ("1. a\n\n   -     x\nlazy\n2. c\n", vec![1]),
            ("Para.\n\n-     x\nlazy\n2. c\n", vec![]),
            ("1.     x\nlazy\n2. c\n", vec![1]),
        ] {
            let body = parse(text);
            assert_eq!(numbers(&body), entries, "{text:?}");
        }
    }

    #[test]
    fn an_empty_bullet_after_a_top_level_paragraph_is_its_text() {
        for text in ["Para.\n*\n2. x\n", "Para.\n+\n2. x\n"] {
            let body = parse(text);
            assert!(body.entries.is_empty(), "{text:?}");
            assert_eq!(body.outside.len(), 4, "{text:?}");
        }
    }

    #[test]
    fn a_single_dash_after_a_top_level_paragraph_underlines_it() {
        let body = parse("Para.\n-\n2. x\n");
        assert_eq!(numbers(&body), [2]);
        assert_eq!(body.outside, ["Para.", "-"]);
    }

    #[test]
    fn a_thematic_break_underline_or_closed_fence_is_not_a_paragraph() {
        for between in [
            "\n---\n",
            "Intro\n---\n",
            "Intro\n===\n",
            "```\ncode\n```\n",
        ] {
            let text = format!(
                "1. Use TOML. **Superseded by:** 2.\n\n{between}2. Use JSON. **Supersedes:** 1.\n"
            );
            let body = parse(&text);
            assert_eq!(numbers(&body), [1, 2], "{between}");
            assert_eq!(body.entries[1].supersedes, [1], "{between}");
        }
        assert!(parse("Intro\n===\n===\n2. Text.\n").entries.is_empty());
    }

    #[test]
    fn an_escaped_backtick_opens_no_code_span() {
        let body = parse(
            "1. Use TOML. **Superseded by:** 2.\n\
             2. Write \\` for a backtick. **Supersedes:** 1. Then `x`.\n",
        );
        let entry = &body.entries[1];
        assert_eq!(entry.supersedes, [1]);
        assert_eq!(
            entry.words,
            ["Write", "\\`", "for", "a", "backtick.", "Then", "`x`."]
        );
        assert_eq!(
            parse("2. A \\\\`**Supersedes:** 1.` span.\n").entries[0].supersedes,
            [] as [u64; 0]
        );
    }

    #[test]
    fn the_title_date_is_the_first_date_in_the_bold_run_opening_the_text() {
        assert_eq!(
            title_date("**Ruling (2026-10-26, after 2026-10-25).** Text."),
            Some("2026-10-26")
        );
        assert_eq!(
            title_date("**Lint reads `**Supersedes:**` marks (2026-10-26).** Text."),
            Some("2026-10-26")
        );
        for text in [
            "Text **2026-10-26** more.",
            "**Ruling (2026-10-26) over **TOML**.** Text.",
            "**Ruling (2026-10-26). Text, as **ruled**.",
            "**Ruling.** Recorded 2026-10-26.",
            "Ruling recorded 2026-10-26.",
            "**Ruling (2026-10-26).",
            "**Ruling (2026-1-26).**",
            "**Ruling (20261026).**",
            "****",
            "",
        ] {
            assert_eq!(title_date(text), None, "{text}");
        }
    }

    #[test]
    fn an_entry_takes_its_date_from_a_title_wrapped_across_lines() {
        let body = parse("5. **A ruling wrapped\n   over two lines (2026-10-26).** Text.\n");
        assert_eq!(body.entries[0].date.as_deref(), Some("2026-10-26"));
    }

    #[test]
    fn a_title_with_a_nested_bold_run_carries_no_date() {
        let body = parse("5. **A ruling **and** its date (2026-10-26).** Text.\n");
        assert_eq!(body.entries[0].date, None);
    }

    #[test]
    fn a_mark_before_the_title_is_not_the_title() {
        let body = parse("5. **Supersedes:** 3. **A ruling (2026-10-26).** Text.\n");
        assert_eq!(body.entries[0].date.as_deref(), Some("2026-10-26"));
    }

    #[test]
    fn a_legacy_note_names_entries_apart_from_the_marks() {
        let body = parse("1. One. SUPERSEDED by 2,\n   3. **Superseded by:** 4.\n");
        let entry = &body.entries[0];
        assert_eq!(entry.noted, [2, 3]);
        assert_eq!(entry.superseded_by, [4]);
        assert_eq!(entry.words, ["One."]);
    }

    #[test]
    fn a_legacy_note_takes_a_full_stop_directly_after_its_last_number() {
        for (text, words) in [
            ("1. One. SUPERSEDED by 2. Two.\n", vec!["One.", "Two."]),
            (
                "1. One. SUPERSEDED by 2 (in part).\n",
                vec!["One.", "(in", "part)."],
            ),
            (
                "1. One. SUPERSEDED by 2, then 3.\n",
                vec!["One.", ",", "then", "3."],
            ),
        ] {
            let entry = &parse(text).entries[0];
            assert_eq!(entry.noted, [2], "{text}");
            assert_eq!(entry.words, words, "{text}");
        }
        assert_eq!(
            parse("1. SUPERSEDED by none.\n").entries[0].noted,
            [] as [u64; 0]
        );
    }

    #[test]
    fn a_mark_or_note_inside_a_word_leaves_the_rest_of_it_a_word() {
        let body = parse(
            "1. One.\n   - _SUPERSEDED by 2 (this bullet only)._\n   \
             - _**Superseded by:** 3.)_ (**Supersedes:** 0.)\n",
        );
        let entry = &body.entries[0];
        assert_eq!(entry.noted, [2]);
        assert_eq!(entry.superseded_by, [3]);
        assert_eq!(entry.supersedes, [0]);
        assert_eq!(
            entry.words,
            [
                "One.", "-", "_", "(this", "bullet", "only)._", "-", "_", ")_", "(", ")"
            ]
        );
    }

    #[test]
    fn code_hides_a_legacy_note() {
        for text in [
            "1. One. `SUPERSEDED by 2.`\n",
            "1. One. ``x SUPERSEDED\n   by 2. y``\n",
            "1. One.\n\n   ```\n   SUPERSEDED by 2.\n   ```\n",
        ] {
            assert!(parse(text).entries[0].noted.is_empty(), "{text}");
        }
    }

    #[test]
    fn words_split_on_unicode_white_space() {
        let body = parse("1. Use\u{a0}TOML\u{2003}now.\n");
        assert_eq!(body.entries[0].words, ["Use", "TOML", "now."]);
    }

    #[test]
    fn a_numbered_list_nested_in_a_bullet_is_no_entry() {
        for text in [
            "- **Decided:** Do it:\n  1. One.\n  2. Two.\n",
            "### 121. Title\n\n- **Decided:** Do it:\n  1. One.\n  2. Two.\n",
            " - Do it:\n   1. One.\n   2. Two.\n",
            "  * Do it:\n    1. One.\n    2. Two.\n",
            "   + Do it:\n     1. One.\n     2. Two.\n",
            "-   Do it:\n    1. One.\n    2. Two.\n",
            "- Do it\nlazily:\n  1. One.\n  2. Two.\n",
            "- Do it:\n\n  1. One.\n\n  2. Two.\n",
            "- Do it:\n  - this way:\n    1. One.\n  2. Two.\n",
        ] {
            let body = parse(text);
            assert!(body.entries.is_empty(), "{text}");
            assert_eq!(body.outside.last(), Some(&"Two."), "{text}");
        }
    }

    #[test]
    fn a_numbered_list_nested_in_a_bullet_inside_an_entry_is_the_entry_s() {
        for text in [
            "1. Ruling:\n- Do it:\n  1. One.\n  2. Two.\n3. Next.\n",
            "1. Ruling.\n\n- Do it:\n\n  2. Two.\n3. Next.\n",
        ] {
            let body = parse(text);
            assert_eq!(numbers(&body), [1, 3], "{text}");
            assert_eq!(body.entries[0].words.last(), Some(&"Two."), "{text}");
        }
    }

    #[test]
    fn a_numbered_list_at_column_0_after_a_bullet_and_a_blank_line_is_entries() {
        for text in [
            "- Do it.\n\n1. One.\n2. Two.\n",
            "- Do it:\n  1. Nested.\n\n1. One.\n2. Two.\n",
        ] {
            let body = parse(text);
            assert_eq!(numbers(&body), [1, 2], "{text}");
            assert_eq!(body.entries[1].words, ["Two."], "{text}");
        }
    }

    #[test]
    fn a_level_two_heading_opening_with_a_number_is_an_entry() {
        let body = parse(
            "# Register\n\nIntro.\n\n## 1. Registry format\n\nUse TOML. **Rejected:** JSON.\n\n\
             ## 2. Version control\n\nUse git.\n",
        );
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(body.entries[0].marker, "1.");
        assert_eq!(body.entries[0].preceded, 3);
        assert_eq!(
            body.entries[0].words,
            [
                "Registry",
                "format",
                "Use",
                "TOML.",
                "**Rejected:**",
                "JSON."
            ]
        );
        assert_eq!(body.entries[1].words, ["Version", "control", "Use", "git."]);
        assert_eq!(body.outside, ["#", "Register", "Intro."]);
    }

    #[test]
    fn a_numbered_list_at_the_top_level_of_a_heading_entry_is_the_entry_s() {
        let body = parse(
            "## 1. Registry format\n\nUse TOML.\n\n## 2. Version control\n\nThree reasons:\n\n\
             1. Every host offers it.\n2. Every tool reads it.\n3. Signed commits come free.\n\n\
             Set aside: Mercurial.\n",
        );
        assert_eq!(numbers(&body), [1, 2]);
        assert_eq!(
            body.entries[1].words,
            [
                "Version",
                "control",
                "Three",
                "reasons:",
                "1.",
                "Every",
                "host",
                "offers",
                "it.",
                "2.",
                "Every",
                "tool",
                "reads",
                "it.",
                "3.",
                "Signed",
                "commits",
                "come",
                "free.",
                "Set",
                "aside:",
                "Mercurial."
            ]
        );
        assert_eq!(body.outside, [] as [&str; 0]);
    }

    #[test]
    fn where_a_heading_entry_exists_no_numbered_list_item_is_an_entry() {
        let body = parse("1. One.\n2. Two.\n\n## 3. Three\n\nText.\n");
        assert_eq!(numbers(&body), [3]);
        assert_eq!(body.entries[0].words, ["Three", "Text."]);
        assert_eq!(body.outside, ["1.", "One.", "2.", "Two."]);
        let body = parse("## 3. Three\n\nText.\n\n## Later\n\n4. Four.\n");
        assert_eq!(numbers(&body), [3]);
        assert_eq!(body.outside, ["##", "Later", "4.", "Four."]);
    }

    #[test]
    fn a_heading_entry_ends_at_a_top_level_heading_of_level_one_or_two_or_a_thematic_break() {
        for (block, outside) in [
            ("## Later", vec!["##", "Later"]),
            ("# Later", vec!["#", "Later"]),
            ("## 2. Later ##", vec!["##", "2.", "Later", "##"]),
            ("## 2. Later #", vec!["##", "2.", "Later", "#"]),
            ("---", vec!["---"]),
            ("***", vec!["***"]),
            ("- - -", vec!["-", "-", "-"]),
        ] {
            let text = format!("## 1. Use TOML\n\nText.\n\n{block}\n\nCoda.\n");
            let body = parse(&text);
            assert_eq!(numbers(&body), [1], "{block}");
            assert_eq!(body.entries[0].words, ["Use", "TOML", "Text."], "{block}");
            let mut expected = outside;
            expected.push("Coda.");
            assert_eq!(body.outside, expected, "{block}");
        }
    }

    #[test]
    fn a_deeper_heading_inside_a_heading_entry_is_part_of_it() {
        for level in ["###", "####", "#####", "######"] {
            let text = format!("## 1. Use TOML\n\n{level} 2. Reasons\n\nText.\n\n## 2. Next\n");
            let body = parse(&text);
            assert_eq!(numbers(&body), [1, 2], "{level}");
            assert_eq!(
                body.entries[0].words,
                ["Use", "TOML", level, "2.", "Reasons", "Text."],
                "{level}"
            );
            assert!(body.outside.is_empty(), "{level}");
        }
    }

    #[test]
    fn a_heading_entry_s_number_is_the_one_written() {
        let body = parse("## 7. Seven\n\n## 3. Three\n\n## 7. Seven again\n");
        assert_eq!(numbers(&body), [7, 3, 7]);
        assert_eq!(body.entries[2].words, ["Seven", "again"]);
    }

    #[test]
    fn a_heading_whose_number_carries_a_suffix_is_no_entry() {
        let body = parse("## 1. One\n\nText.\n\n## 2a. Corrected\n\nMore.\n\n## 3. Three\n");
        assert_eq!(numbers(&body), [1, 3]);
        assert_eq!(body.entries[0].words, ["One", "Text."]);
        assert_eq!(body.outside, ["##", "2a.", "Corrected", "More."]);
    }

    #[test]
    fn a_heading_entry_follows_the_atx_heading_rules() {
        for text in [
            "## 3. Title\n",
            "##  3.  Title\n",
            "##\t3.\tTitle\n",
            " ## 3. Title\n",
            "   ## 3. Title\n",
            "## 3. Title \n",
            "## 3. Title#\n",
        ] {
            let body = parse(text);
            assert_eq!(numbers(&body), [3], "{text:?}");
            assert_eq!(body.entries[0].marker, "3.", "{text:?}");
            assert!(body.entries[0].words[0].starts_with("Title"), "{text:?}");
            assert!(body.outside.is_empty(), "{text:?}");
        }
        for text in [
            "    ## 3. Title\n",
            "##3. Title\n",
            "## 3.\n",
            "## 3. \n",
            "## 3.Title\n",
            "## 3 Title\n",
            "### 3. Title\n",
            "# 3. Title\n",
            "## 3. Title ##\n",
        ] {
            assert!(parse(text).entries.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn a_heading_entry_line_ending_in_a_carriage_return_is_trimmed_like_a_space() {
        let body = parse("## 3. Title\r\n\r\nText.\r\n");
        assert_eq!(numbers(&body), [3]);
        assert_eq!(body.entries[0].words, ["Title", "Text."]);
        assert!(parse("## 3.\r\n").entries.is_empty());
        assert!(parse("## 3. \r\n").entries.is_empty());
    }

    #[test]
    fn a_numbered_heading_opening_a_bullet_or_a_block_quote_is_no_entry() {
        for text in ["- ## 3. Title\n", "> ## 3. Title\n"] {
            assert!(parse(text).entries.is_empty(), "{text:?}");
        }
    }

    #[test]
    fn a_backtick_on_a_heading_entry_line_opens_no_code_span_into_the_paragraph_below() {
        let body = parse("## 1. A `\nText **Supersedes:** 0. `\n");
        assert_eq!(body.entries[0].supersedes, [0]);
        assert_eq!(body.entries[0].words, ["A", "`", "Text", "`"]);
        let body = parse("1. A `\n   Text **Supersedes:** 0. `\n");
        assert_eq!(body.entries[0].supersedes, [] as [u64; 0]);
    }

    #[test]
    fn a_numbered_heading_inside_a_fence_or_a_list_item_opens_no_entry() {
        let body = parse("## 1. One\n\n```\n## 2. Two\n```\n");
        assert_eq!(numbers(&body), [1]);
        assert_eq!(
            body.entries[0].words,
            ["One", "```", "##", "2.", "Two", "```"]
        );
        let body = parse("1. One.\n\n   ## 2. Two\n");
        assert_eq!(numbers(&body), [1]);
        assert_eq!(body.entries[0].words, ["One.", "##", "2.", "Two"]);
    }

    #[test]
    fn marks_in_heading_entries_name_their_entries() {
        let body = parse(
            "## 1. Registry format\n\nUse TOML. **Superseded by:** 3.\n\n\
             ## 2. Registry layout\n\nOne file. SUPERSEDED by 3.\n\n\
             ## 3. Registry format and layout\n\nOne JSON file per kind. **Supersedes:** 1, 2.\n",
        );
        assert_eq!(numbers(&body), [1, 2, 3]);
        assert_eq!(body.entries[0].superseded_by, [3]);
        assert_eq!(body.entries[1].noted, [3]);
        assert_eq!(body.entries[2].supersedes, [1, 2]);
        assert_eq!(
            body.entries[2].words,
            [
                "Registry", "format", "and", "layout", "One", "JSON", "file", "per", "kind."
            ]
        );
    }

    #[test]
    fn a_top_level_setext_heading_ends_a_heading_entry_before_its_text() {
        for underline in ["=====", "-----"] {
            let text = format!("## 1. Use TOML\n\nText.\n\nNotes\n{underline}\n\nCoda.\n");
            let body = parse(&text);
            assert_eq!(numbers(&body), [1], "{underline}");
            assert_eq!(
                body.entries[0].words,
                ["Use", "TOML", "Text."],
                "{underline}"
            );
            assert_eq!(body.outside, ["Notes", underline, "Coda."], "{underline}");
        }
    }

    #[test]
    fn content_of_heading_entries_carries_their_numbers_without_the_hashes() {
        let body = parse(
            "# Register\n\n## 1. A\n\nUse TOML. **Superseded by:** 2.\n\n## Later\n\n\
             ## 2. B\n\nUse JSON.\n",
        );
        assert_eq!(
            body.content(),
            [
                "#", "Register", "1.", "A", "Use", "TOML.", "##", "Later", "2.", "B", "Use",
                "JSON."
            ]
        );
    }
}
