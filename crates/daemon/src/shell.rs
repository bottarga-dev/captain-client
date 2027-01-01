//! Reads a shell command line the way a shell would split it, far enough to see which programs it starts and with what.
//! It runs nothing. What it cannot work out it marks as unknown instead of guessing.

use std::cell::Cell;

/// One piece of a word.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    /// Text as written, quotes removed.
    Text(String),
    /// `$NAME`, `${NAME}`, `$1`, `$@`, or `~` as `HOME`, and whether it is in quotes. Outside them its value is split into words.
    Var(String, bool),
    /// `$(...)`, backticks or `<(...)`: a command line of its own, which the shell runs first. Also whether it is in quotes.
    Sub(String, bool),
    /// `*`, `?` or `[` outside quotes.
    Glob(char),
    /// `{` or `}` outside quotes.
    Brace(char),
    /// Anything else the shell would fill in, such as `$?` or `${x:-y}`.
    Unknown,
}

pub type Word = Vec<Part>;

/// One program with its arguments.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Simple {
    pub words: Vec<Word>,
    /// Text given as its input, by `<<` or `<<<`.
    pub input: Option<Word>,
    /// The file its input is read from.
    pub reads: Option<Word>,
    /// The file its output is written to.
    pub writes: Option<Word>,
    /// Its output is the input of the next one.
    pub piped: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Simple(Simple),
    /// `( ... )`: what it changes, such as the folder, ends with it.
    Group(Vec<Node>),
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Word(Word),
    /// `;`, `&&`, `|`, a new line and the like.
    End { pipe: bool },
    Open,
    Close,
    /// A redirection, with the word after it.
    To { input: bool, text: bool, target: Word },
    /// The text of a `<<` document, once it has been read.
    Input(String),
}

/// Stands for what cannot be told, in text that is read again. It reads as a variable that is never set.
pub const UNKNOWN: &str = "${_}";

/// The word as text that a shell would read the same way again: variables stay variables.
pub fn written(word: &Word) -> String {
    word.iter()
        .map(|part| match part {
            Part::Text(text) => text.clone(),
            Part::Var(name, _) => format!("${{{name}}}"),
            Part::Sub(inner, _) => format!("$({inner})"),
            Part::Glob(c) | Part::Brace(c) => c.to_string(),
            Part::Unknown => UNKNOWN.into(),
        })
        .collect()
}

/// How far the lexer may look ahead, all in all, before it gives up.
const MOST_LOOKS: usize = 10_000_000;

/// Nothing if the text takes too long to read.
pub fn parse(text: &str) -> Option<Vec<Node>> {
    let mut lexer = Lexer { chars: text.chars().collect(), at: 0, tokens: vec![], waiting: vec![], looked: Cell::new(0) };
    lexer.run();
    (lexer.looked.get() <= MOST_LOOKS).then(|| nodes(&lexer.tokens, &mut 0, false))
}

fn nodes(tokens: &[Token], at: &mut usize, inner: bool) -> Vec<Node> {
    let (mut out, mut now) = (vec![], Simple::default());
    let end = |now: &mut Simple, out: &mut Vec<Node>, piped: bool| {
        let mut done = std::mem::take(now);
        done.piped = piped;
        if done != (Simple { piped, ..Simple::default() }) {
            out.push(Node::Simple(done));
        }
    };
    while let Some(token) = tokens.get(*at) {
        *at += 1;
        match token {
            Token::Word(word) => now.words.push(word.clone()),
            Token::End { pipe } => end(&mut now, &mut out, *pipe),
            Token::Open => {
                end(&mut now, &mut out, false);
                out.push(Node::Group(nodes(tokens, at, true)));
            }
            Token::Close if inner => break,
            // A bracket that closes nothing, as after a pattern of `case`.
            Token::Close => end(&mut now, &mut out, false),
            Token::To { input: false, target, .. } => now.writes = Some(target.clone()),
            Token::To { text: true, target, .. } => now.input = Some(target.clone()),
            Token::To { target, .. } => now.reads = Some(target.clone()),
            Token::Input(text) => now.input = Some(vec![Part::Text(text.clone())]),
        }
    }
    end(&mut now, &mut out, false);
    out
}

struct Lexer {
    chars: Vec<char>,
    at: usize,
    tokens: Vec<Token>,
    /// `<<` documents whose text starts on the next line: the token to replace, the word that ends it, and whether tabs are stripped.
    waiting: Vec<(usize, String, bool)>,
    /// How many characters were looked at ahead of time, to tell a sum from a group.
    looked: Cell<usize>,
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn run(&mut self) {
        while let Some(c) = self.peek(0) {
            match c {
                '\n' => {
                    self.at += 1;
                    self.tokens.push(Token::End { pipe: false });
                    self.documents();
                }
                ' ' | '\t' | '\r' => self.at += 1,
                '\\' if self.peek(1) == Some('\n') => self.at += 2,
                '#' => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.at += 1;
                    }
                }
                ';' => {
                    self.at += if self.peek(1) == Some(';') { 2 } else { 1 };
                    self.tokens.push(Token::End { pipe: false });
                }
                '&' if matches!(self.peek(1), Some('>')) => self.redirect(),
                '&' => {
                    self.at += if self.peek(1) == Some('&') { 2 } else { 1 };
                    self.tokens.push(Token::End { pipe: false });
                }
                '|' => {
                    let pipe = self.peek(1) != Some('|');
                    self.at += if matches!(self.peek(1), Some('|' | '&')) { 2 } else { 1 };
                    self.tokens.push(Token::End { pipe });
                }
                '(' if self.arithmetic(self.at).is_some() => {
                    let word = self.sum();
                    self.tokens.push(Token::Word(word));
                }
                '(' => {
                    self.at += 1;
                    self.tokens.push(Token::Open);
                }
                ')' => {
                    self.at += 1;
                    self.tokens.push(Token::Close);
                }
                '<' | '>' if self.peek(1) != Some('(') => self.redirect(),
                _ => {
                    let word = self.word();
                    // A number right before a redirection says which output is meant, as in `2>`.
                    let number = matches!(word.as_slice(), [Part::Text(t)] if t.chars().all(|c| c.is_ascii_digit()));
                    if !(number && matches!(self.peek(0), Some('<' | '>')) && self.peek(1) != Some('(')) {
                        self.tokens.push(Token::Word(word));
                    }
                }
            }
        }
    }

    fn redirect(&mut self) {
        let start = self.at;
        while matches!(self.peek(0), Some('<' | '>' | '&' | '|')) && self.at - start < 3 {
            self.at += 1;
        }
        let mut sign: String = self.chars[start..self.at].iter().collect();
        if sign == "<<" && self.peek(0) == Some('-') {
            self.at += 1;
            sign.push('-');
        }
        while matches!(self.peek(0), Some(' ' | '\t')) {
            self.at += 1;
        }
        let target = self.word();
        if sign == "<<" || sign == "<<-" {
            // The word that ends the document is taken as written.
            let ends: String = target.iter().map(|p| if let Part::Text(t) = p { t.clone() } else { written(&vec![p.clone()]) }).collect();
            self.waiting.push((self.tokens.len(), ends, sign == "<<-"));
            self.tokens.push(Token::Input(String::new()));
        } else {
            self.tokens.push(Token::To { input: sign.starts_with('<'), text: sign == "<<<", target });
        }
    }

    /// Reads the text of the `<<` documents that were announced on the line just ended.
    fn documents(&mut self) {
        for (token, ends, strip) in std::mem::take(&mut self.waiting) {
            let mut text = String::new();
            while self.at < self.chars.len() {
                let stop = self.chars[self.at..].iter().position(|c| *c == '\n').map_or(self.chars.len(), |n| self.at + n);
                let line: String = self.chars[self.at..stop].iter().collect();
                self.at = (stop + 1).min(self.chars.len());
                let line = if strip { line.trim_start_matches('\t') } else { &line };
                if line == ends {
                    break;
                }
                text += line;
                text.push('\n');
            }
            self.tokens[token] = Token::Input(text);
        }
    }

    fn word(&mut self) -> Word {
        let mut word: Word = vec![];
        let start = self.at;
        while let Some(c) = self.peek(0) {
            match c {
                ' ' | '\t' | '\r' | '\n' | ';' | '&' | '|' | '(' | ')' => break,
                '<' | '>' if self.peek(1) == Some('(') => {
                    self.at += 1;
                    let inner = self.inside();
                    word.push(Part::Sub(inner, false));
                }
                '<' | '>' => break,
                '\\' => {
                    self.at += 1;
                    match self.peek(0) {
                        Some('\n') => {}
                        Some(c) => text(&mut word, c),
                        None => break,
                    }
                    self.at += 1;
                }
                '\'' => {
                    self.at += 1;
                    text(&mut word, "");
                    while let Some(c) = self.peek(0) {
                        self.at += 1;
                        if c == '\'' {
                            break;
                        }
                        text(&mut word, c);
                    }
                }
                '"' => {
                    self.at += 1;
                    text(&mut word, "");
                    while let Some(c) = self.peek(0) {
                        match c {
                            '"' => break,
                            '\\' if matches!(self.peek(1), Some('"' | '\\' | '$' | '`' | '\n')) => {
                                if self.peek(1) != Some('\n') {
                                    text(&mut word, self.peek(1).unwrap_or_default());
                                }
                                self.at += 2;
                            }
                            '$' | '`' => self.filled(&mut word, true),
                            c => {
                                text(&mut word, c);
                                self.at += 1;
                            }
                        }
                    }
                    self.at += 1;
                }
                '$' if self.peek(1) == Some('\'') => {
                    // Text with `\n` and the like in it.
                    self.at += 2;
                    let start = self.at;
                    while self.peek(0).is_some_and(|c| c != '\'') {
                        self.at += if self.peek(0) == Some('\\') { 2 } else { 1 };
                    }
                    self.at = self.at.min(self.chars.len());
                    let inner = unescape(&self.chars[start..self.at].iter().collect::<String>());
                    // A zero byte ends the text.
                    text(&mut word, inner.split('\0').next().unwrap_or_default());
                    self.at += 1;
                }
                '$' | '`' => self.filled(&mut word, false),
                '~' if self.at == start && matches!(self.peek(1), None | Some('/' | ' ' | '\t' | '\n' | ';' | '&' | '|' | ')')) => {
                    word.push(Part::Var("HOME".into(), true));
                    self.at += 1;
                }
                '*' | '?' | '[' => {
                    word.push(Part::Glob(c));
                    self.at += 1;
                }
                '{' | '}' => {
                    word.push(Part::Brace(c));
                    self.at += 1;
                }
                c => {
                    text(&mut word, c);
                    self.at += 1;
                }
            }
        }
        word
    }

    /// Something that starts with `$` or a backtick.
    fn filled(&mut self, word: &mut Word, quoted: bool) {
        if self.peek(0) == Some('`') {
            self.at += 1;
            let mut inner = String::new();
            while let Some(c) = self.peek(0) {
                self.at += 1;
                match c {
                    '`' => break,
                    '\\' if matches!(self.peek(0), Some('`' | '\\' | '$')) => {
                        inner.push(self.peek(0).unwrap_or_default());
                        self.at += 1;
                    }
                    c => inner.push(c),
                }
            }
            return word.push(Part::Sub(inner, quoted));
        }
        self.at += 1;
        match self.peek(0) {
            Some('(') if self.arithmetic(self.at).is_some() => word.extend(self.sum()),
            Some('(') => {
                let inner = self.inside();
                word.push(Part::Sub(inner, quoted));
            }
            Some('{') => {
                let start = self.at + 1;
                let mut depth = 0;
                while let Some(c) = self.peek(0) {
                    self.at += 1;
                    depth += match c { '{' => 1, '}' => -1, _ => 0 };
                    if depth == 0 {
                        break;
                    }
                }
                let name: String = self.chars[start..(self.at - 1).max(start)].iter().collect();
                let given = name == "@" || name == "*" || (!name.is_empty() && name.chars().all(|c| c.is_ascii_digit()));
                word.push(if given || is_name(&name) { Part::Var(name, quoted) } else { Part::Unknown });
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let start = self.at;
                while self.peek(0).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    self.at += 1;
                }
                word.push(Part::Var(self.chars[start..self.at].iter().collect(), quoted));
            }
            Some(c) if c.is_ascii_digit() || "@*".contains(c) => {
                self.at += 1;
                word.push(Part::Var(c.into(), quoted));
            }
            Some(c) if "?!#$-".contains(c) => {
                self.at += 1;
                word.push(Part::Unknown);
            }
            _ => text(word, '$'),
        }
    }

    /// If `((` starts here and is a sum, not a group in a group, the place right after its `))`.
    fn arithmetic(&self, start: usize) -> Option<usize> {
        if self.chars.get(start..start + 2)? != ['(', '('] {
            return None;
        }
        let (mut at, mut depth, mut quote) = (start, 0, None);
        while let Some(c) = self.chars.get(at).copied() {
            at += 1;
            self.looked.set(self.looked.get() + 1);
            if self.looked.get() > MOST_LOOKS {
                return None;
            }
            match (quote, c) {
                (_, '\\') => at += 1,
                (None, '\'' | '"') => quote = Some(c),
                (Some(q), c) if q == c => quote = None,
                (None, '(') => depth += 1,
                (None, ')') => {
                    depth -= 1;
                    // The bracket that closes the second one must be followed by the one that closes the first.
                    if depth == 1 {
                        return (self.chars.get(at) == Some(&')')).then_some(at + 1);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Reads the sum here. Its value is not worked out, but what it runs to get there is kept.
    fn sum(&mut self) -> Word {
        let end = self.arithmetic(self.at).unwrap_or(self.chars.len());
        let mut inner = Lexer { chars: self.chars[self.at + 2..end.saturating_sub(2).max(self.at + 2)].to_vec(), at: 0, tokens: vec![], waiting: vec![], looked: self.looked.clone() };
        let mut word = vec![];
        while let Some(c) = inner.peek(0) {
            match c {
                '$' | '`' => inner.filled(&mut word, true),
                _ => inner.at += 1,
            }
        }
        word.retain(|part| matches!(part, Part::Sub(..)));
        word.push(Part::Unknown);
        self.looked = inner.looked;
        self.at = end;
        word
    }

    /// The text between the bracket here and the one that closes it, minding quotes and `<<` documents.
    fn inside(&mut self) -> String {
        let (start, mut depth, mut quote) = (self.at + 1, 0, None);
        let mut documents: Vec<String> = vec![];
        while let Some(c) = self.peek(0) {
            self.at += 1;
            match (quote, c) {
                (_, '\\') => self.at += 1,
                (None, '\'' | '"') => quote = Some(c),
                (Some(q), c) if q == c => quote = None,
                // `<<` in a sum is not a document.
                (None, '(') if depth > 0 && self.arithmetic(self.at - 1).is_some() => self.at = self.arithmetic(self.at - 1).unwrap_or(self.at),
                (None, '(') => depth += 1,
                (None, ')') => depth -= 1,
                (None, '<') if self.peek(0) == Some('<') && self.peek(1) != Some('<') && self.chars.get(self.at.wrapping_sub(2)) != Some(&'<') => {
                    self.at += 1;
                    while matches!(self.peek(0), Some('-' | ' ' | '\t')) {
                        self.at += 1;
                    }
                    let from = self.at;
                    while self.peek(0).is_some_and(|c| !" \t\n;&|()<>".contains(c)) {
                        self.at += 1;
                    }
                    documents.push(self.chars[from..self.at].iter().filter(|c| !"'\"\\".contains(**c)).collect());
                }
                (None, '\n') => {
                    // The text of a document is not code: a bracket or a quote in it means nothing.
                    for ends in std::mem::take(&mut documents) {
                        while self.at < self.chars.len() {
                            let stop = self.chars[self.at..].iter().position(|c| *c == '\n').map_or(self.chars.len(), |n| self.at + n);
                            let line: String = self.chars[self.at..stop].iter().collect();
                            self.at = (stop + 1).min(self.chars.len());
                            if line.trim_start_matches('\t') == ends {
                                break;
                            }
                        }
                    }
                }
                _ => {}
            }
            if depth == 0 {
                break;
            }
        }
        let end = if depth == 0 { self.at - 1 } else { self.at }.min(self.chars.len());
        self.chars[start.min(end)..end].iter().collect()
    }
}

/// What `\n`, `\x41` and the like stand for in `$'...'`, and for `printf` and `echo`.
pub fn unescape(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let (mut out, mut at) = (String::new(), 0);
    while let Some(c) = chars.get(at).copied() {
        at += 1;
        let Some(next) = chars.get(at).copied().filter(|_| c == '\\') else {
            out.push(c);
            continue;
        };
        at += 1;
        // A number: how many digits it may have, and of which kind.
        let (most, base) = match next {
            'x' => (2, 16),
            'u' => (4, 16),
            'U' => (8, 16),
            '0'..='7' => {
                at -= 1;
                (3, 8)
            }
            _ => (0, 10),
        };
        let digits: String = chars[at..].iter().take(most).take_while(|c| c.is_digit(base)).collect();
        if !digits.is_empty() {
            at += digits.len();
            out.extend(u32::from_str_radix(&digits, base).ok().and_then(char::from_u32));
            continue;
        }
        match next {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'e' | 'E' => out.push('\x1b'),
            'f' => out.push('\x0c'),
            'v' => out.push('\x0b'),
            '\\' | '\'' | '"' | '?' => out.push(next),
            other => out.extend(['\\', other]),
        }
    }
    out
}

/// The words that a word with `{a,b}` in it stands for, or nothing if they are more than `most`.
/// A range such as `{1..9}` becomes a pattern, because only where it leads matters.
pub fn braces(word: &Word, most: usize) -> Option<Vec<Word>> {
    fn expand(mut front: Word, rest: &[Part], out: &mut Vec<Word>, most: usize) -> bool {
        let Some(open) = rest.iter().position(|p| *p == Part::Brace('{')) else {
            front.extend_from_slice(rest);
            out.push(front);
            return out.len() <= most;
        };
        front.extend_from_slice(&rest[..open]);
        let (mut depth, mut choices, mut close) = (0, vec![Word::new()], None);
        for (at, part) in rest.iter().enumerate().skip(open + 1) {
            match part {
                Part::Brace('}') if depth == 0 => {
                    close = Some(at);
                    break;
                }
                Part::Text(text) if depth == 0 => {
                    for (n, piece) in text.split(',').enumerate() {
                        if n > 0 {
                            choices.push(vec![]);
                        }
                        choices.last_mut().unwrap().push(Part::Text(piece.into()));
                    }
                    continue;
                }
                Part::Brace(c) => depth += if *c == '{' { 1 } else { -1 },
                _ => {}
            }
            choices.last_mut().unwrap().push(part.clone());
        }
        let end = |text: &str| text.parse::<i64>().is_ok() || (text.len() == 1 && text.chars().all(|c| c.is_ascii_alphabetic()));
        let range = matches!(choices.as_slice(), [only] if matches!(only.as_slice(), [Part::Text(t)] if t.split_once("..").is_some_and(|(from, to)| end(from) && end(to.split("..").next().unwrap_or_default()))));
        match close {
            Some(close) if choices.len() > 1 => choices.into_iter().all(|mut choice| {
                choice.extend_from_slice(&rest[close + 1..]);
                expand(front.clone(), &choice, out, most)
            }),
            Some(close) if range => {
                front.push(Part::Glob('*'));
                expand(front, &rest[close + 1..], out, most)
            }
            // Just a bracket, as in `{}` or `HEAD@{1}`.
            _ => {
                front.push(Part::Brace('{'));
                expand(front, &rest[open + 1..], out, most)
            }
        }
    }
    let mut out = vec![];
    expand(vec![], word, &mut out, most).then_some(out)
}

pub fn is_name(text: &str) -> bool {
    !text.is_empty() && !text.starts_with(|c: char| c.is_ascii_digit()) && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Adds to the text at the end of the word, or starts one. Adding nothing still marks a word that is there but empty, such as `''`.
fn text(word: &mut Word, more: impl ToString) {
    match word.last_mut() {
        Some(Part::Text(text)) => text.push_str(&more.to_string()),
        _ => word.push(Part::Text(more.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Vec<Node> {
        super::parse(text).unwrap()
    }

    fn simple(node: &Node) -> Vec<String> {
        match node {
            Node::Simple(s) => s.words.iter().map(written).collect(),
            Node::Group(_) => vec!["(group)".into()],
        }
    }

    #[test]
    fn splits_a_line_into_programs_and_arguments() {
        let all: Vec<Vec<String>> = parse("cd a && git push 'x y' \"q\"\\ r; echo hi | sh\nls # not this").iter().map(simple).collect();
        assert_eq!(all, [vec!["cd", "a"], vec!["git", "push", "x y", "q r"], vec!["echo", "hi"], vec!["sh"], vec!["ls"]]);
        let Node::Simple(echo) = &parse("echo hi | sh")[0] else { panic!() };
        assert!(echo.piped);
    }

    #[test]
    fn keeps_what_the_shell_fills_in_apart_from_text() {
        let Node::Simple(s) = &parse("rm $HOME/x \"${dir}/y\" '$z' ~/a $(pwd)/b `pwd` $1 *.txt")[0] else { panic!() };
        assert_eq!(s.words[1], vec![Part::Var("HOME".into(), false), Part::Text("/x".into())]);
        assert_eq!(s.words[2], vec![Part::Text(String::new()), Part::Var("dir".into(), true), Part::Text("/y".into())]);
        assert_eq!(s.words[3], vec![Part::Text("$z".into())]);
        assert_eq!(s.words[4], vec![Part::Var("HOME".into(), true), Part::Text("/a".into())]);
        assert_eq!(s.words[5], vec![Part::Sub("pwd".into(), false), Part::Text("/b".into())]);
        assert_eq!(s.words[6], vec![Part::Sub("pwd".into(), false)]);
        assert_eq!(s.words[7], vec![Part::Var("1".into(), false)]);
        assert_eq!(s.words[8], vec![Part::Glob('*'), Part::Text(".txt".into())]);
    }

    #[test]
    fn reads_redirections_documents_and_groups() {
        let all = parse("bash <<EOF 2>&1\ngit push -f\nEOF\n(cd /tmp; ls) > out.txt; sh <<< 'echo hi'");
        let Node::Simple(bash) = &all[0] else { panic!() };
        assert_eq!((simple(&all[0]), bash.input.as_ref().map(written)), (vec!["bash".to_string()], Some("git push -f\n".into())));
        let Node::Group(inner) = &all[1] else { panic!() };
        assert_eq!(inner.iter().map(simple).collect::<Vec<_>>(), [vec!["cd", "/tmp"], vec!["ls"]]);
        let Node::Simple(sh) = all.last().unwrap() else { panic!() };
        assert_eq!(sh.input.as_ref().map(written).as_deref(), Some("echo hi"));
        let Node::Simple(cat) = &parse("cat > a.sh")[0] else { panic!() };
        assert_eq!(cat.writes.as_ref().map(written).as_deref(), Some("a.sh"));
    }

    #[test]
    fn reads_escapes_sums_and_braces() {
        assert_eq!(unescape(r#"a\nb\t\\\'\"\x41\101\q"#), "a\nb\t\\'\"AA\\q");
        let all: Vec<Vec<String>> = parse("(( x = 1 << 2 ))\nls\n((a); (b))\necho $(( 1 <<\n2 ))\nls").iter().map(simple).collect();
        assert_eq!(all, [vec![UNKNOWN], vec!["ls"], vec!["(group)"], vec!["echo", UNKNOWN], vec!["ls"]]);
        let expand = |text: &str| {
            let Node::Simple(s) = &parse(text)[0] else { panic!() };
            braces(&s.words[0], 10).map(|all| all.iter().map(written).collect::<Vec<_>>())
        };
        assert_eq!(expand("a{b,c{d,e}}f").unwrap(), ["abf", "acdf", "acef"]);
        assert_eq!(expand("x{1..9}").unwrap(), ["x*"]);
        assert_eq!(expand("HEAD@{1}").unwrap(), ["HEAD@{1}"]);
        assert_eq!(expand("{}").unwrap(), ["{}"]);
        assert_eq!(expand("{a,b}{a,b}{a,b}{a,b}"), None);
        // Far too many brackets to look through.
        assert!(super::parse(&"(".repeat(500_000)).is_none());
    }
}
