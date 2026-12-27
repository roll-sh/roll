//! Regular expressions that look around, refer back or hold on to what they took (`(?=…)`, `(?<!…)`,
//! `\1`, `(?>…)`, `a++`): a matcher that tries one way after the other.
//!
//! Such a pattern can ask for more tries than there is time for, so each call has a [`Budget`] of
//! steps, each of them short, and stops when the statement is cancelled. ICU, whose expressions MySQL
//! has, gives up the same way (3699). Classes of characters are read by `regex-syntax`, so they mean
//! here what they mean in the patterns the `regex` crate takes.

use crate::error::{Error, Result};
use crate::work::Work;
use regex_syntax::ParserBuilder;
use regex_syntax::hir::{Class, HirKind};
use std::iter::Peekable;
use std::str::CharIndices;

/// Groups in groups.
const DEEPEST: usize = 100;
/// Bytes of a pattern, and instructions once its repetitions are written out.
const PATTERN: usize = 64 << 10;
const LONGEST: usize = 20_000;
/// Ways not tried yet: 32 bytes each.
const WAYS: usize = 1 << 20;
const STEPS: usize = 10_000_000;

/// Where each group of a match begins and ends; `None` for one that took no part.
pub type Groups = Vec<Option<(usize, usize)>>;

/// What one call may still do.
pub struct Budget<'a> {
    left: usize,
    pub work: &'a mut Work,
}

impl<'a> Budget<'a> {
    pub fn new(s: &str, work: &'a mut Work) -> Budget<'a> {
        // Enough to go through a long text once, whatever its length.
        Budget { left: STEPS.saturating_add(s.len().saturating_mul(32)), work }
    }

    /// Work that is more than a step: so many words to copy.
    fn charge(&mut self, words: usize) {
        self.left = self.left.saturating_sub(words / 8);
    }

    fn step(&mut self) -> Result<()> {
        if self.left == 0 {
            return Err(Error::new(3699, "Timeout exceeded in regular expression match."));
        }
        self.left -= 1;
        self.work.step(1)
    }
}

/// Ranges of characters, sorted.
type Set = Box<[(char, char)]>;

#[derive(Clone, Copy, Debug, PartialEq)]
enum At {
    TextStart,
    /// The end, or before the line break that ends the text.
    TextEnd,
    VeryEnd,
    LineStart,
    LineEnd,
    Word,
    NoWord,
}

#[derive(Clone, Debug)]
enum Node {
    Set(usize),
    At(At),
    /// In either case, or in its own.
    Back(usize, bool),
    Group(Box<Node>, usize),
    All(Vec<Node>),
    One(Vec<Node>),
    Repeat { of: Box<Node>, least: u32, most: Option<u32>, greedy: bool },
    Atomic(Box<Node>),
    Look { of: Box<Node>, ahead: bool, not: bool },
}

#[derive(Debug)]
enum Do {
    Set(usize),
    At(At),
    Back(usize, bool),
    /// Remember where it is.
    Save(usize),
    /// On to the first; the second is a way to try later.
    Try(usize, usize),
    Go(usize),
    /// Again, unless the last round took nothing.
    Again { slot: usize, to: usize },
    /// What follows up to `end` by itself: taken whole, and not tried again.
    Atomic { end: usize },
    Look { end: usize, not: bool },
    /// Over the characters before, `least` to `most` of them.
    Behind { end: usize, not: bool, least: usize, most: usize, slot: usize },
    /// Only where `Behind` began.
    Here(usize),
    Done,
}

pub struct Look {
    code: Vec<Do>,
    sets: Vec<Set>,
    word: usize,
    groups: usize,
    slots: usize,
    /// Nodes written so far, those that need no instruction too.
    written: usize,
}

#[derive(Clone, Copy)]
struct Flags {
    fold: bool,
    dot: bool,
    multi: bool,
}

fn code(code: u16, message: &str) -> Error {
    Error::new(code, message)
}

struct Reader<'a> {
    text: &'a str,
    chars: Peekable<CharIndices<'a>>,
    flags: Flags,
    sets: Vec<Set>,
    groups: usize,
    names: Vec<(String, usize)>,
}

impl Look {
    pub fn new(pattern: &str, fold: bool, dot: bool, multi: bool) -> Result<Look> {
        super::regexp::roomy(pattern, || Look::new_here(pattern, fold, dot, multi))
    }

    fn new_here(pattern: &str, fold: bool, dot: bool, multi: bool) -> Result<Look> {
        if pattern.len() > PATTERN {
            return Err(code(3698, "Overflow in the regular expression backtrack stack."));
        }
        let mut r = Reader { text: pattern, chars: pattern.char_indices().peekable(), flags: Flags { fold, dot, multi }, sets: Vec::new(), groups: 1, names: Vec::new() };
        let word = r.set("\\w")?;
        let node = r.either(0)?;
        if r.chars.peek().is_some() {
            return Err(code(3691, "Mismatched parenthesis in regular expression."));
        }
        let mut l = Look { code: Vec::new(), sets: r.sets, word, groups: r.groups, slots: 2 * r.groups, written: 0 };
        l.put(&node)?;
        l.code.push(Do::Done);
        Ok(l)
    }

    /// The bytes it takes, about.
    pub fn size(&self) -> usize {
        self.code.len() * size_of::<Do>() + self.sets.iter().map(|s| s.len() * size_of::<(char, char)>()).sum::<usize>()
    }

    /// The groups of the first match from `at` on; the whole match is the first.
    pub fn find(&self, s: &str, at: usize, budget: &mut Budget) -> Result<Option<Groups>> {
        let mut slots = vec![usize::MAX; self.slots];
        for start in s[at..].char_indices().map(|(i, _)| at + i).chain([s.len()]) {
            slots.fill(usize::MAX);
            budget.charge(slots.len());
            if let Some(end) = self.run(0, start, s, &mut slots, budget)? {
                (slots[0], slots[1]) = (start, end);
                return Ok(Some(slots[..2 * self.groups].chunks(2).map(|g| (g[1] != usize::MAX).then_some((g[0], g[1]))).collect()));
            }
        }
        Ok(None)
    }

    fn has(&self, set: usize, c: char) -> bool {
        self.sets[set].binary_search_by(|(low, high)| {
            if *high < c { std::cmp::Ordering::Less } else if *low > c { std::cmp::Ordering::Greater } else { std::cmp::Ordering::Equal }
        }).is_ok()
    }

    fn holds(&self, at: At, s: &str, pos: usize) -> bool {
        let before = || s[..pos].chars().next_back();
        let after = || s[pos..].chars().next();
        let word = |c: Option<char>| c.is_some_and(|c| self.has(self.word, c));
        match at {
            At::TextStart => pos == 0,
            At::VeryEnd => pos == s.len(),
            At::TextEnd => matches!(&s[pos..], "" | "\n" | "\r\n" | "\r"),
            At::LineStart => pos == 0 || before() == Some('\n') && pos < s.len(),
            At::LineEnd => matches!(after(), None | Some('\n')),
            At::Word => word(before()) != word(after()),
            At::NoWord => word(before()) == word(after()),
        }
    }

    /// From an instruction to the `Done` it comes to: where the match ends.
    fn run(&self, from: usize, start: usize, s: &str, slots: &mut [usize], budget: &mut Budget) -> Result<Option<usize>> {
        enum Way {
            Try { pc: usize, pos: usize },
            /// A slot as it was, on the way back.
            Was { slot: usize, value: usize },
        }
        let (mut pc, mut pos) = (from, start);
        let mut ways: Vec<Way> = Vec::new();
        loop {
            budget.step()?;
            let mut on = true;
            match &self.code[pc] {
                Do::Done => return Ok(Some(pos)),
                Do::Set(set) => match s[pos..].chars().next().filter(|c| self.has(*set, *c)) {
                    Some(c) => (pc, pos) = (pc + 1, pos + c.len_utf8()),
                    None => on = false,
                },
                Do::At(at) => if self.holds(*at, s, pos) { pc += 1 } else { on = false },
                Do::Here(slot) => if slots[*slot] == pos { pc += 1 } else { on = false },
                Do::Back(group, fold) => match (slots[2 * group], slots[2 * group + 1]) {
                    (a, b) if b != usize::MAX && a <= b => match took(&s[a..b], &s[pos..], *fold) {
                        Some(n) => {
                            budget.charge(n / 2);
                            (pc, pos) = (pc + 1, pos + n);
                        }
                        None => on = false,
                    },
                    // Of a group that took no part.
                    _ => on = false,
                },
                Do::Save(slot) => {
                    ways.push(Way::Was { slot: *slot, value: slots[*slot] });
                    slots[*slot] = pos;
                    pc += 1;
                }
                Do::Try(first, second) => {
                    ways.push(Way::Try { pc: *second, pos });
                    pc = *first;
                }
                Do::Go(to) => pc = *to,
                Do::Again { slot, to } => pc = if slots[*slot] == pos { pc + 1 } else { *to },
                Do::Atomic { end } | Do::Look { end, not: false } => {
                    let mut own = slots.to_vec();
                    budget.charge(slots.len());
                    match self.run(pc + 1, pos, s, &mut own, budget)? {
                        Some(to) => {
                            for (slot, new) in own.iter().enumerate().filter(|(i, new)| slots[*i] != **new).map(|(i, n)| (i, *n)).collect::<Vec<_>>() {
                                ways.push(Way::Was { slot, value: slots[slot] });
                                slots[slot] = new;
                            }
                            if matches!(self.code[pc], Do::Atomic { .. }) {
                                pos = to;
                            }
                            pc = *end;
                        }
                        None => on = false,
                    }
                }
                Do::Look { end, not: true } => match self.run(pc + 1, pos, s, &mut slots.to_vec(), budget)? {
                    Some(_) => on = false,
                    None => pc = *end,
                },
                Do::Behind { end, not, least, most, slot } => {
                    let mut own = slots.to_vec();
                    own[*slot] = pos;
                    let starts = [pos].into_iter().chain(s[..pos].char_indices().rev().map(|(i, _)| i));
                    let mut found = false;
                    for at in starts.take(most + 1).skip(*least) {
                        budget.step()?;
                        budget.charge(slots.len());
                        if self.run(pc + 1, at, s, &mut own.clone(), budget)?.is_some() {
                            found = true;
                            break;
                        }
                    }
                    if found != *not { pc = *end } else { on = false }
                }
            }
            if ways.len() > WAYS {
                return Err(code(3698, "Overflow in the regular expression backtrack stack."));
            }
            while !on {
                match ways.pop() {
                    None => return Ok(None),
                    Some(Way::Was { slot, value }) => slots[slot] = value,
                    Some(Way::Try { pc: p, pos: at }) => {
                        (pc, pos) = (p, at);
                        on = true;
                    }
                }
            }
        }
    }

    // -- writing the instructions

    fn put(&mut self, n: &Node) -> Result<()> {
        self.written += 1;
        if self.code.len().max(self.written) > LONGEST {
            return Err(code(3698, "Overflow in the regular expression backtrack stack."));
        }
        match n {
            Node::Set(set) => self.code.push(Do::Set(*set)),
            Node::At(at) => self.code.push(Do::At(*at)),
            Node::Back(group, fold) => self.code.push(Do::Back(*group, *fold)),
            Node::Group(of, group) => {
                self.code.push(Do::Save(2 * group));
                self.put(of)?;
                self.code.push(Do::Save(2 * group + 1));
            }
            Node::All(list) => list.iter().try_for_each(|n| self.put(n))?,
            Node::One(list) => {
                let mut ends = Vec::new();
                for (i, n) in list.iter().enumerate() {
                    let at = self.code.len();
                    let last = i + 1 == list.len();
                    if !last {
                        self.code.push(Do::Try(at + 1, 0));
                    }
                    self.put(n)?;
                    if !last {
                        ends.push(self.code.len());
                        self.code.push(Do::Go(0));
                        self.code[at] = Do::Try(at + 1, self.code.len());
                    }
                }
                let end = self.code.len();
                ends.into_iter().for_each(|e| self.code[e] = Do::Go(end));
            }
            Node::Repeat { of, least, most, greedy } => {
                (0..*least).try_for_each(|_| self.put(of))?;
                let way = |inside: usize, outside: usize| if *greedy { Do::Try(inside, outside) } else { Do::Try(outside, inside) };
                match most {
                    None => {
                        let slot = self.slots;
                        self.slots += 1;
                        let at = self.code.len();
                        self.code.push(Do::Go(0));
                        self.code.push(Do::Save(slot));
                        self.put(of)?;
                        self.code.push(Do::Again { slot, to: at });
                        self.code[at] = way(at + 1, self.code.len());
                    }
                    Some(most) => {
                        let mut tries = Vec::new();
                        for _ in *least..*most {
                            tries.push(self.code.len());
                            self.code.push(Do::Go(0));
                            self.put(of)?;
                        }
                        let end = self.code.len();
                        tries.into_iter().for_each(|t| self.code[t] = way(t + 1, end));
                    }
                }
            }
            Node::Atomic(of) => self.by_itself(of, None, |end| Do::Atomic { end })?,
            Node::Look { of, ahead: true, not } => self.by_itself(of, None, |end| Do::Look { end, not: *not })?,
            Node::Look { of, ahead: false, not } => {
                let too_long = || code(3695, "The look-behind assertion exceeds the limit in regular expression.");
                let (least, most) = width(of).ok_or_else(too_long)?;
                let slot = self.slots;
                self.slots += 1;
                self.by_itself(of, Some(slot), |end| Do::Behind { end, not: *not, least, most, slot })?;
            }
        }
        Ok(())
    }

    fn by_itself(&mut self, of: &Node, here: Option<usize>, what: impl FnOnce(usize) -> Do) -> Result<()> {
        let at = self.code.len();
        self.code.push(Do::Done);
        self.put(of)?;
        self.code.extend(here.map(Do::Here));
        self.code.push(Do::Done);
        self.code[at] = what(self.code.len());
        Ok(())
    }
}

/// How many bytes of `text` the group's text takes there.
fn took(group: &str, text: &str, fold: bool) -> Option<usize> {
    if !fold {
        return text.starts_with(group).then_some(group.len());
    }
    let mut rest = text.chars();
    for a in group.chars() {
        let b = rest.next()?;
        if a != b && !a.to_lowercase().eq(b.to_lowercase()) {
            return None;
        }
    }
    Some(text.len() - rest.as_str().len())
}

/// The fewest and the most characters it takes; `None` without a bound, or for one far away.
fn width(n: &Node) -> Option<(usize, usize)> {
    const FAR: usize = 1000;
    let (least, most) = match n {
        Node::Set(_) => (1, 1),
        Node::At(_) | Node::Look { .. } => (0, 0),
        Node::Back(..) => return None,
        Node::Group(of, _) | Node::Atomic(of) => width(of)?,
        Node::All(list) => list.iter().try_fold((0, 0), |a, n| width(n).map(|b| (a.0 + b.0, a.1 + b.1)))?,
        Node::One(list) => {
            let all = list.iter().map(width).collect::<Option<Vec<_>>>()?;
            (all.iter().map(|w| w.0).min()?, all.iter().map(|w| w.1).max()?)
        }
        Node::Repeat { of, least, most, .. } => {
            let w = width(of)?;
            (w.0.checked_mul(*least as usize)?, w.1.checked_mul((*most)? as usize)?)
        }
    };
    (most <= FAR).then_some((least, most))
}

impl Reader<'_> {
    fn next(&mut self) -> Option<char> {
        self.chars.next().map(|(_, c)| c)
    }

    fn eat(&mut self, s: &str) -> bool {
        if !self.rest().starts_with(s) {
            return false;
        }
        s.chars().for_each(|_| { self.chars.next(); });
        true
    }

    fn place(&mut self) -> usize {
        self.chars.peek().map_or(self.text.len(), |(i, _)| *i)
    }

    fn rest(&mut self) -> &str {
        let at = self.place();
        &self.text[at..]
    }

    fn wrong(&mut self) -> Error {
        let before = &self.text[..self.place()];
        let line = before.matches('\n').count() + 1;
        let column = before.rsplit('\n').next().unwrap_or_default().chars().count();
        Error::new(3688, format!("Syntax error in regular expression on line {line}, character {column}."))
    }

    /// A class as `regex-syntax` reads it: `[a-z]`, `\d`, `.`, or a character by itself.
    fn set(&mut self, text: &str) -> Result<usize> {
        let hir = ParserBuilder::new().case_insensitive(self.flags.fold).dot_matches_new_line(self.flags.dot).build().parse(text);
        let set: Set = match hir.map(|h| h.into_kind()) {
            Ok(HirKind::Class(Class::Unicode(c))) => c.ranges().iter().map(|r| (r.start(), r.end())).collect(),
            Ok(HirKind::Class(Class::Bytes(c))) => c.ranges().iter().map(|r| (r.start() as char, r.end() as char)).collect(),
            Ok(HirKind::Literal(l)) => match std::str::from_utf8(&l.0).ok().map(|s| s.chars().collect::<Vec<_>>()).as_deref() {
                Some([c]) => [(*c, *c)].into(),
                _ => return Err(self.wrong()),
            },
            Ok(_) => return Err(self.wrong()),
            Err(_) if text.starts_with('\\') => return Err(code(3689, "Unrecognized escape sequence in regular expression.")),
            Err(_) => return Err(self.wrong()),
        };
        // The word class is there from the beginning; others are few enough to look through.
        let at = self.sets.iter().position(|s| *s == set).unwrap_or(self.sets.len());
        if at == self.sets.len() {
            self.sets.push(set);
        }
        Ok(at)
    }

    fn either(&mut self, depth: usize) -> Result<Node> {
        if depth > DEEPEST {
            return Err(code(3698, "Overflow in the regular expression backtrack stack."));
        }
        let mut list = vec![self.all(depth)?];
        while self.eat("|") {
            list.push(self.all(depth)?);
        }
        Ok(if list.len() == 1 { list.pop().unwrap() } else { Node::One(list) })
    }

    fn all(&mut self, depth: usize) -> Result<Node> {
        let mut list = Vec::new();
        while !matches!(self.chars.peek(), None | Some((_, '|' | ')'))) {
            let Some(n) = self.atom(depth)? else { continue };
            list.push(self.repeated(n)?);
        }
        Ok(Node::All(list))
    }

    fn repeated(&mut self, mut n: Node) -> Result<Node> {
        loop {
            let (least, most) = match self.chars.peek().map(|c| c.1) {
                Some('*') => (0, None),
                Some('+') => (1, None),
                Some('?') => (0, Some(1)),
                Some('{') => {
                    self.next();
                    let found = self.bounds()?;
                    n = self.with_bounds(n, found)?;
                    continue;
                }
                _ => return Ok(n),
            };
            self.next();
            n = self.with_bounds(n, (least, most))?;
        }
    }

    fn with_bounds(&mut self, n: Node, (least, most): (u32, Option<u32>)) -> Result<Node> {
        let lazy = self.eat("?");
        let holds = !lazy && self.eat("+");
        let r = Node::Repeat { of: Box::new(n), least, most, greedy: !lazy };
        Ok(if holds { Node::Atomic(Box::new(r)) } else { r })
    }

    /// After `{`.
    fn bounds(&mut self) -> Result<(u32, Option<u32>)> {
        if !self.chars.peek().is_some_and(|c| c.1.is_ascii_digit()) {
            return Err(self.wrong());
        }
        let inside = self.rest().split_once('}').map(|(i, _)| i.to_string()).ok_or_else(|| code(3692, "Incorrect description of a {min,max} interval."))?;
        self.eat(&inside);
        self.next();
        let number = |s: &str| -> Result<u32> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(code(3692, "Incorrect description of a {min,max} interval."));
            }
            s.parse().map_err(|_| code(3694, "Number is too big in regular expression."))
        };
        let (least, most) = match inside.split_once(',') {
            None => (number(&inside)?, Some(number(&inside)?)),
            Some((a, "")) => (number(a)?, None),
            Some((a, b)) => (number(a)?, Some(number(b)?)),
        };
        if most.is_some_and(|m| m < least) {
            return Err(code(3693, "The maximum is less than the minumum in a {min,max} interval."));
        }
        Ok((least, most))
    }

    /// `None` for what is no part of the pattern: `(?i)`.
    fn atom(&mut self, depth: usize) -> Result<Option<Node>> {
        let start = self.place();
        let c = self.next().expect("the caller looked");
        Ok(Some(match c {
            '(' => return self.group(depth),
            '^' => Node::At(if self.flags.multi { At::LineStart } else { At::TextStart }),
            '$' => Node::At(if self.flags.multi { At::LineEnd } else { At::TextEnd }),
            '.' => Node::Set(self.set(".")?),
            '[' => {
                self.bracket()?;
                let end = self.place();
                let text = self.text;
                Node::Set(self.set(&text[start..end])?)
            }
            '\\' => self.escape(start)?,
            '*' | '+' | '?' | '{' => return Err(self.wrong()),
            c => Node::Set(self.set(&regex_syntax::escape(c.encode_utf8(&mut [0; 4])))?),
        }))
    }

    /// Past the `]` that ends a class: there are classes in classes.
    fn bracket(&mut self) -> Result<()> {
        let mut depth = 1;
        self.eat("^");
        self.eat("]");
        loop {
            match self.next() {
                None => return Err(code(3696, "The regular expression contains an unclosed bracket expression.")),
                Some('\\') => drop(self.next()),
                Some('[') => depth += 1,
                Some(']') => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                }
                Some(_) => {}
            }
        }
    }

    fn escape(&mut self, start: usize) -> Result<Node> {
        let unknown = || code(3689, "Unrecognized escape sequence in regular expression.");
        let c = self.next().ok_or_else(unknown)?;
        let digits = |r: &mut Self, n: usize| (0..n).for_each(|_| if r.chars.peek().is_some_and(|c| c.1.is_ascii_hexdigit()) { r.next(); });
        match c {
            'b' => return Ok(Node::At(At::Word)),
            'B' => return Ok(Node::At(At::NoWord)),
            'A' => return Ok(Node::At(At::TextStart)),
            'z' => return Ok(Node::At(At::VeryEnd)),
            'Z' => return Ok(Node::At(At::TextEnd)),
            '1'..='9' => {
                let mut n = c as usize - '0' as usize;
                // As many digits as still name a group.
                while let Some(d) = self.chars.peek().and_then(|c| c.1.to_digit(10)).filter(|d| n * 10 + (*d as usize) < self.groups) {
                    n = n * 10 + d as usize;
                    self.next();
                }
                return if n < self.groups { Ok(Node::Back(n, self.flags.fold)) } else { Err(code(3694, "Invalid back-reference in regular expression.")) };
            }
            'k' => {
                let name = self.eat("<").then(|| self.name()).flatten().ok_or_else(unknown)?;
                let n = self.names.iter().find(|(k, _)| *k == name).map(|(_, n)| *n);
                return n.map(|n| Node::Back(n, self.flags.fold)).ok_or_else(|| code(3694, "Invalid back-reference in regular expression."));
            }
            'p' | 'P' | 'x' | 'u' | 'U' if self.eat("{") => while self.next().ok_or_else(unknown)? != '}' {},
            'p' | 'P' => drop(self.next()),
            'x' => digits(self, 2),
            'u' => digits(self, 4),
            'U' => digits(self, 8),
            _ => {}
        }
        let end = self.place();
        let text = self.text;
        Ok(Node::Set(self.set(&text[start..end])?))
    }

    /// Up to `>`.
    fn name(&mut self) -> Option<String> {
        let name = self.rest().split_once('>')?.0.to_string();
        self.eat(&name);
        self.next();
        (!name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric())).then_some(name)
    }

    /// After `(`.
    fn group(&mut self, depth: usize) -> Result<Option<Node>> {
        let look = [("?=", true, false), ("?!", true, true), ("?<=", false, false), ("?<!", false, true)];
        let before = self.flags;
        let look = look.into_iter().find(|(s, ..)| self.eat(s));
        let mut own = None;
        let atomic = look.is_none() && self.eat("?>");
        if look.is_none() && !atomic {
            if self.eat("?<") {
                own = Some(self.groups);
                let name = self.name().ok_or_else(|| code(3700, "A capture group has an invalid name."))?;
                self.names.push((name, self.groups));
            } else if self.eat("?") {
                let mut on = true;
                loop {
                    match self.next() {
                        Some('-') => on = false,
                        Some('i') => self.flags.fold = on,
                        Some('m') => self.flags.multi = on,
                        Some('s') => self.flags.dot = on,
                        Some(':') => break,
                        // For the rest of the group it is in.
                        Some(')') => return Ok(None),
                        _ => return Err(self.wrong()),
                    }
                }
            } else {
                own = Some(self.groups);
            }
            self.groups += own.is_some() as usize;
        }
        let inside = Box::new(self.either(depth + 1)?);
        self.flags = before;
        if !self.eat(")") {
            return Err(code(3691, "Mismatched parenthesis in regular expression."));
        }
        Ok(Some(match (look, own) {
            (Some((_, ahead, not)), _) => Node::Look { of: inside, ahead, not },
            (None, Some(n)) => Node::Group(inside, n),
            (None, None) if atomic => Node::Atomic(inside),
            (None, None) => *inside,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(pattern: &str, s: &str) -> Option<String> {
        let l = Look::new(pattern, false, false, false).unwrap();
        l.find(s, 0, &mut Budget::new(s, &mut Work::default())).unwrap().map(|g| {
            g.iter().map(|g| g.map_or("-", |(a, b)| &s[a..b])).collect::<Vec<_>>().join(",")
        })
    }

    #[test]
    fn it_looks_around_and_refers_back() {
        for (pattern, s, want) in [
            ("foo(?=bar)", "foobaz foobar", Some("foo")), ("foo(?!bar)", "foobar foobaz", Some("foo")), ("(?<=\\$)\\d+", "a1 $42", Some("42")),
            ("(?<!\\$)\\b\\d+", "$42 17", Some("17")), ("(\\w)\\1", "abccd", Some("cc,c")), ("(?<q>['\"]).*?\\k<q>", "say \"it's\" now", Some("\"it's\",\"")),
            ("^(?=.*\\d)(?=.*[a-z]).{6,}$", "abc123", Some("abc123")), ("^(?=.*\\d)(?=.*[a-z]).{6,}$", "abcdef", None),
            ("(?>a+)ab", "aaab", None), ("a++b", "aaab", Some("aaab")), ("(?<=a|bc)d", "bcd", Some("d")), ("(?i)(ab)\\1", "xABab", Some("ABab,AB")),
            ("(a*)*(?!b)", "aac", Some("aa,")), ("(?:a|(b))\\1", "ab", None), ("x(?=(y))", "xy", Some("x,y")), ("(?<=^|,)[^,]*(?=,|$)", "ä,b", Some("ä")),
        ] {
            assert_eq!(found(pattern, s).as_deref(), want, "{pattern} in {s}");
        }
        assert_eq!(Look::new("(?<=a*)b", false, false, false).err().unwrap().code, 3695);
        assert_eq!(Look::new("(a)\\2", false, false, false).err().unwrap().code, 3694);
        assert_eq!(Look::new("(?=a", false, false, false).err().unwrap().code, 3691);
    }

    #[test]
    fn a_pattern_that_tries_forever_is_stopped() {
        let s = "a".repeat(40) + "!";
        let l = Look::new("^(?=(a+)+$)", false, false, false).unwrap();
        let began = std::time::Instant::now();
        assert_eq!(l.find(&s, 0, &mut Budget::new(&s, &mut Work::default())).unwrap_err().code, 3699);
        assert!(began.elapsed().as_secs() < 10);
        // A long text is gone through all the same.
        let long = "ab ".repeat(300_000) + "x";
        let l = Look::new("(?<=b )x", false, false, false).unwrap();
        assert!(l.find(&long, 0, &mut Budget::new(&long, &mut Work::default())).unwrap().is_some());
        let many = Look::new("((a{100}){100}){100}(?!b)", false, false, false);
        assert_eq!(many.err().unwrap().code, 3698);
    }
}
