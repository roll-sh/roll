//! How much HTML one document may have. [`Room::take`] parses it as the cleaner will and stops at
//! the limits. They count, never time: a document always gets the same answer.

use html5ever::interface::tree_builder::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, LocalName, Namespace, QualName, local_name, ns};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};

/// Elements one document has at most.
const MAX_ELEMENTS: usize = 100_000;
/// What their attributes hold together.
const MAX_ATTRIBUTES: usize = 24 << 20;
/// Elements in one another (browsers stop at the same).
const MAX_DEPTH: usize = 512;
/// Attributes of one tag: the parser compares each with all before it.
const MAX_TAG_ATTRIBUTES: usize = 1000;
/// Looking through elements and their attributes, all told ([`Count::put`]).
const MAX_WORK: usize = 5_000_000;
/// The marks and line breaks in the markdown of all cells.
const MAX_MARKS: usize = 512 << 10;
/// Cells of their tables, with those a short row is filled up with.
const MAX_CELLS: usize = 500_000;
/// Addresses, written out in full.
const MAX_ADDRESSES: usize = 24 << 20;
/// Read at a time: the limits are looked at in between.
const STEP: usize = 4 << 10;
const NONE: usize = usize::MAX;

/// What a document may still take: a notebook's cells share one.
pub struct Room {
    /// Bytes of attached pictures (each use is the whole picture again).
    pub pictures: usize,
    /// Bytes of links' and pictures' addresses.
    pub addresses: usize,
    marks: usize,
    cells: usize,
    elements: usize,
    attributes: usize,
    work: usize,
}

impl Room {
    pub fn new(pictures: usize) -> Room {
        Room { pictures, addresses: MAX_ADDRESSES, marks: MAX_MARKS, cells: MAX_CELLS, elements: MAX_ELEMENTS, attributes: MAX_ATTRIBUTES, work: MAX_WORK }
    }

    /// Takes what reading `md` needs: a few nodes for each mark or line break in it, and its tables'
    /// cells. Letters, digits, spaces and base64 make none by themselves.
    pub fn read(&mut self, md: &str) -> bool {
        let marks = md.bytes().filter(|b| b.is_ascii() && !(b.is_ascii_alphanumeric() || matches!(b, b' ' | b'+' | b'/' | b'='))).count();
        spend(&mut self.marks, marks) && spend(&mut self.cells, cells(md))
    }

    pub fn address(&mut self, url: &str) -> bool {
        spend(&mut self.addresses, url.len())
    }

    /// Takes what `html` needs, or answers false when it needs more than there is (nothing is left
    /// then).
    pub fn take(&mut self, html: &str) -> bool {
        if !tags_fit(html) {
            self.elements = 0;
            return false;
        }
        let count = Count {
            nodes: RefCell::default(),
            elements: Cell::new(self.elements),
            attributes: Cell::new(self.attributes),
            work: Cell::new(self.work),
            late: Cell::new(0),
            over: Cell::new(false),
        };
        count.node(None, 0, false);
        let mut parser = html5ever::parse_fragment(count, html5ever::ParseOpts::default(), div(), vec![], false);
        let mut rest = html;
        while !rest.is_empty() {
            let mut at = rest.len().min(STEP);
            // A byte order mark is dropped where a piece begins: only the text's own first may be.
            while !rest.is_char_boundary(at) || rest[at..].starts_with('\u{feff}') {
                at += 1;
            }
            parser.process(StrTendril::from_slice(&rest[..at]));
            rest = &rest[at..];
            if parser.tokenizer.sink.sink.over.get() {
                self.elements = 0;
                return false;
            }
        }
        let count = parser.finish();
        let fits = !count.over.get();
        self.elements = if fits { count.elements.get() } else { 0 };
        self.attributes = count.attributes.get();
        self.work = count.work.get();
        fits
    }
}

/// Takes `n` of `left`, or all of it and answers false.
fn spend(left: &mut usize, n: usize) -> bool {
    let rest = left.checked_sub(n);
    *left = rest.unwrap_or(0);
    rest.is_some()
}

/// The cells `md`'s tables have at most: every line up to a blank one, which ends a table, times the
/// columns of the widest line in between that can stand under a table's header (`|---|:-:|`).
fn cells(md: &str) -> usize {
    let (mut all, mut columns, mut lines) = (0, 0, 0);
    let mut rest = md.as_bytes();
    while !rest.is_empty() {
        let end = rest.iter().position(|b| matches!(b, b'\n' | b'\r')).unwrap_or(rest.len());
        let (line, after) = rest.split_at(end);
        rest = after.strip_prefix(b"\r\n").or_else(|| after.get(1..)).unwrap_or_default();
        if line.iter().all(|b| matches!(b, b' ' | b'\t')) {
            all += columns * lines;
            (columns, lines) = (0, 0);
            continue;
        }
        lines += 1;
        let bars = line.iter().filter(|b| **b == b'|').count();
        if bars > 0 && line.contains(&b'-') && line.iter().all(|b| matches!(b, b'|' | b':' | b'-' | b'>' | b' ' | b'\t' | b'\x0b' | b'\x0c')) {
            columns = columns.max(bars + 1);
        }
    }
    all + columns * lines
}

/// Where in a tag a byte is, as the HTML standard's tokenizer has it.
#[derive(Clone, Copy)]
enum Place {
    TagName,
    BeforeName,
    Name,
    AfterName,
    BeforeValue,
    DoubleQuoted,
    SingleQuoted,
    Unquoted,
}

/// Whether every tag has at most [`MAX_TAG_ATTRIBUTES`]. Which `<` opens a tag depends on what's
/// before it (a comment, a quote), so all of them are followed at once: `most` is, for each place
/// one can be at, the most attributes of those there.
fn tags_fit(html: &str) -> bool {
    use Place::*;
    let bytes = html.as_bytes();
    let letter = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_alphabetic);
    let mut most = [None::<usize>; 8];
    for (i, &b) in bytes.iter().enumerate() {
        let space = matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'\x0c');
        let mut next = [None::<usize>; 8];
        for place in [TagName, BeforeName, Name, AfterName, BeforeValue, DoubleQuoted, SingleQuoted, Unquoted] {
            let Some(mut n) = most[place as usize] else { continue };
            let to = match (place, b) {
                (DoubleQuoted, b'"') | (SingleQuoted, b'\'') => BeforeName,
                (DoubleQuoted | SingleQuoted, _) => place,
                (BeforeValue, b'"') => DoubleQuoted,
                (BeforeValue, b'\'') => SingleQuoted,
                (_, b'>') => continue,
                (BeforeValue, _) if space => BeforeValue,
                (Unquoted, _) if space => BeforeName,
                (BeforeValue | Unquoted, _) => Unquoted,
                (Name | AfterName, b'=') => BeforeValue,
                (_, b'/') => BeforeName,
                (Name | AfterName, _) if space => AfterName,
                (TagName | BeforeName, _) if space => BeforeName,
                (TagName | Name, _) => place,
                (BeforeName | AfterName, _) => {
                    n += 1;
                    if n > MAX_TAG_ATTRIBUTES {
                        return false;
                    }
                    Name
                }
            };
            next[to as usize] = next[to as usize].max(Some(n));
        }
        if b == b'<' && (letter(i + 1) || (bytes.get(i + 1) == Some(&b'/') && letter(i + 2))) {
            next[TagName as usize] = next[TagName as usize].max(Some(0));
        }
        most = next;
    }
    true
}

fn div() -> QualName {
    QualName::new(None, ns!(html), local_name!("div"))
}

struct Node {
    /// `None` for the document, a template's contents and a comment.
    name: Option<QualName>,
    attributes: usize,
    parent: usize,
    /// Every node ever put under it: one that moved on has another parent.
    children: Vec<usize>,
    /// A template's contents.
    contents: usize,
    integration_point: bool,
}

struct Count {
    nodes: RefCell<Vec<Node>>,
    elements: Cell<usize>,
    attributes: Cell<usize>,
    work: Cell<usize>,
    /// Attributes given to the root and the body by later tags of theirs.
    late: Cell<usize>,
    over: Cell<bool>,
}

impl Count {
    /// Takes `n` of what `left` holds.
    fn charge(&self, left: &Cell<usize>, n: usize) {
        match left.get().checked_sub(n) {
            Some(rest) => left.set(rest),
            None => self.over.set(true),
        }
    }

    fn node(&self, name: Option<QualName>, attributes: usize, integration_point: bool) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        nodes.push(Node { name, attributes, parent: NONE, children: Vec::new(), contents: NONE, integration_point });
        nodes.len() - 1
    }

    fn put(&self, parent: usize, child: NodeOrText<usize>) {
        let NodeOrText::AppendNode(child) = child else { return };
        let mut nodes = self.nodes.borrow_mut();
        nodes[child].parent = parent;
        nodes[parent].children.push(child);
        let (mut above, mut depth) = (parent, 0);
        while above != NONE && depth <= MAX_DEPTH {
            above = nodes[above].parent;
            depth += 1;
        }
        if depth > MAX_DEPTH {
            self.over.set(true);
        }
        // What's open is looked through for it, and compared with it attribute by attribute.
        self.charge(&self.work, depth * (1 + nodes[child].attributes));
    }

    /// The cleaner finds an element's place by looking through its siblings: far less for each
    /// than for an open element.
    fn siblings(&self, parent: usize) {
        self.charge(&self.work, self.nodes.borrow()[parent].children.len() / 100);
    }

    fn attributes_of(&self, attrs: &[Attribute]) {
        self.charge(&self.attributes, attrs.iter().map(|a| a.name.local.len() + a.value.len() + 16).sum());
    }
}

/// An element's name as the parser asks for it.
#[derive(Debug)]
struct Name(QualName);

impl ElemName for Name {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }
    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

impl TreeSink for Count {
    type Handle = usize;
    type Output = Count;
    type ElemName<'a> = Name;

    fn finish(self) -> Count {
        self
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> usize {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a usize) -> Name {
        Name(self.nodes.borrow()[*target].name.clone().unwrap_or_else(div))
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> usize {
        self.charge(&self.elements, 1);
        self.attributes_of(&attrs);
        let el = self.node(Some(name), attrs.len(), flags.mathml_annotation_xml_integration_point);
        if flags.template {
            let contents = self.node(None, 0, false);
            let mut nodes = self.nodes.borrow_mut();
            nodes[contents].parent = el;
            nodes[el].contents = contents;
        }
        el
    }

    fn create_comment(&self, _text: StrTendril) -> usize {
        self.charge(&self.elements, 1);
        self.node(None, 0, false)
    }

    fn create_pi(&self, _target: StrTendril, data: StrTendril) -> usize {
        self.create_comment(data)
    }

    fn append(&self, parent: &usize, child: NodeOrText<usize>) {
        self.put(*parent, child);
    }

    fn append_based_on_parent_node(&self, element: &usize, prev_element: &usize, child: NodeOrText<usize>) {
        if self.nodes.borrow()[*element].parent == NONE {
            self.put(*prev_element, child);
        } else {
            self.append_before_sibling(element, child);
        }
    }

    fn append_before_sibling(&self, sibling: &usize, child: NodeOrText<usize>) {
        let above = self.nodes.borrow()[*sibling].parent;
        if above != NONE {
            self.siblings(above);
            self.put(above, child);
        }
    }

    fn append_doctype_to_document(&self, _name: StrTendril, _public_id: StrTendril, _system_id: StrTendril) {}

    fn get_template_contents(&self, target: &usize) -> usize {
        match self.nodes.borrow()[*target].contents {
            NONE => *target,
            contents => contents,
        }
    }

    fn same_node(&self, x: &usize, y: &usize) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn add_attrs_if_missing(&self, _target: &usize, attrs: Vec<Attribute>) {
        self.attributes_of(&attrs);
        self.charge(&self.elements, 1);
        // Each call goes through all there are.
        self.late.set(self.late.get() + attrs.len());
        self.charge(&self.work, self.late.get());
    }

    fn remove_from_parent(&self, target: &usize) {
        let above = self.nodes.borrow()[*target].parent;
        if above != NONE {
            self.siblings(above);
            self.nodes.borrow_mut()[*target].parent = NONE;
        }
    }

    fn reparent_children(&self, node: &usize, new_parent: &usize) {
        let mut nodes = self.nodes.borrow_mut();
        let moved = std::mem::take(&mut nodes[*node].children);
        self.charge(&self.elements, moved.len());
        for child in moved {
            if nodes[child].parent == *node {
                nodes[child].parent = *new_parent;
                nodes[*new_parent].children.push(child);
            }
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, target: &usize) -> bool {
        self.nodes.borrow()[*target].integration_point
    }
}
