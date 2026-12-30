//! Reads a shell command line the way a shell would split it, far enough to see which programs it starts and with what.
//! It runs nothing. What it cannot work out it marks as unknown instead of guessing.

/// One piece of a word.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    /// Text as written, quotes removed.
    Text(String),
    /// `$NAME`, `${NAME}`, or `~` as `HOME`.
    Var(String),
    /// `$(...)`, backticks or `<(...)`: a command line of its own, which the shell runs first.
    Sub(String),
    /// `*`, `?` or `[` outside quotes.
    Glob(char),
    /// `{` or `}` outside quotes.
    Brace(char),
    /// Anything else the shell would fill in, such as `$1` or `${x:-y}`.
    Unknown,
}

pub type Word = Vec<Part>;

/// One program with its arguments.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Simple {
    pub words: Vec<Word>,
    /// Text given as its input, by `<<` or `<<<`.
    pub input: Option<String>,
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

/// The word as text that a shell would read the same way again: variables stay variables.
pub fn written(word: &Word) -> String {
    word.iter()
        .map(|part| match part {
            Part::Text(text) => text.clone(),
            Part::Var(name) => format!("${{{name}}}"),
            Part::Sub(inner) => format!("$({inner})"),
            Part::Glob(c) | Part::Brace(c) => c.to_string(),
            Part::Unknown => "${?}".into(),
        })
        .collect()
}

pub fn parse(text: &str) -> Vec<Node> {
    let tokens = Lexer { chars: text.chars().collect(), at: 0, tokens: vec![], waiting: vec![] }.run();
    nodes(&tokens, &mut 0, false)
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
            Token::To { text: true, target, .. } => now.input = Some(written(target)),
            Token::To { .. } => {}
            Token::Input(text) => now.input = Some(text.clone()),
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
}

impl Lexer {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn run(mut self) -> Vec<Token> {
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
        self.tokens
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
                    word.push(Part::Sub(inner));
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
                            '$' | '`' => self.filled(&mut word),
                            c => {
                                text(&mut word, c);
                                self.at += 1;
                            }
                        }
                    }
                    self.at += 1;
                }
                '$' if self.peek(1) == Some('\'') => {
                    // Text with `\n` and the like in it. What the escapes stand for does not matter here.
                    self.at += 2;
                    text(&mut word, "");
                    while let Some(c) = self.peek(0) {
                        self.at += 1;
                        match c {
                            '\'' => break,
                            '\\' => {
                                text(&mut word, self.peek(0).unwrap_or_default());
                                self.at += 1;
                            }
                            c => text(&mut word, c),
                        }
                    }
                }
                '$' | '`' => self.filled(&mut word),
                '~' if self.at == start && matches!(self.peek(1), None | Some('/' | ' ' | '\t' | '\n' | ';' | '&' | '|' | ')')) => {
                    word.push(Part::Var("HOME".into()));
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
    fn filled(&mut self, word: &mut Word) {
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
            return word.push(Part::Sub(inner));
        }
        self.at += 1;
        match self.peek(0) {
            Some('(') if self.peek(1) == Some('(') => {
                self.inside();
                word.push(Part::Unknown);
            }
            Some('(') => {
                let inner = self.inside();
                word.push(Part::Sub(inner));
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
                word.push(if is_name(&name) { Part::Var(name) } else { Part::Unknown });
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let start = self.at;
                while self.peek(0).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    self.at += 1;
                }
                word.push(Part::Var(self.chars[start..self.at].iter().collect()));
            }
            Some(c) if c.is_ascii_digit() || "?!#@*$-".contains(c) => {
                self.at += 1;
                word.push(Part::Unknown);
            }
            _ => text(word, '$'),
        }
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
        assert_eq!(s.words[1], vec![Part::Var("HOME".into()), Part::Text("/x".into())]);
        assert_eq!(s.words[2], vec![Part::Text(String::new()), Part::Var("dir".into()), Part::Text("/y".into())]);
        assert_eq!(s.words[3], vec![Part::Text("$z".into())]);
        assert_eq!(s.words[4], vec![Part::Var("HOME".into()), Part::Text("/a".into())]);
        assert_eq!(s.words[5], vec![Part::Sub("pwd".into()), Part::Text("/b".into())]);
        assert_eq!(s.words[6], vec![Part::Sub("pwd".into())]);
        assert_eq!(s.words[7], vec![Part::Unknown]);
        assert_eq!(s.words[8], vec![Part::Glob('*'), Part::Text(".txt".into())]);
    }

    #[test]
    fn reads_redirections_documents_and_groups() {
        let all = parse("bash <<EOF 2>&1\ngit push -f\nEOF\n(cd /tmp; ls) > out.txt; sh <<< 'echo hi'");
        let Node::Simple(bash) = &all[0] else { panic!() };
        assert_eq!((simple(&all[0]), bash.input.as_deref()), (vec!["bash".to_string()], Some("git push -f\n")));
        let Node::Group(inner) = &all[1] else { panic!() };
        assert_eq!(inner.iter().map(simple).collect::<Vec<_>>(), [vec!["cd", "/tmp"], vec!["ls"]]);
        let Node::Simple(sh) = all.last().unwrap() else { panic!() };
        assert_eq!(sh.input.as_deref(), Some("echo hi"));
        let Node::Simple(cat) = &parse("cat > a.sh")[0] else { panic!() };
        assert_eq!(cat.writes.as_ref().map(written).as_deref(), Some("a.sh"));
    }
}
