use crate::host::Diagnostic;
use crate::source::{SourceFile, Span};

/// Lexical token carrying exact byte span.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Piece of an interpolated double-quoted string (`"Hello, {$name}!"`).
#[derive(Debug, Clone, PartialEq)]
pub enum StringPart {
    Literal(Vec<u8>),
    /// Tokens of an embedded expression, ending in `Eof`.
    Expr(Vec<Token>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    InlineHtml(Vec<u8>),
    // Keywords
    Echo,
    True,
    False,
    Null,
    If,
    ElseIf,
    Else,
    While,
    Do,
    For,
    Foreach,
    As,
    Switch,
    Case,
    Default,
    Break,
    Continue,
    Exit,
    Array,
    Unset,
    Isset,
    Empty,
    Function,
    Use,
    Return,
    Try,
    Catch,
    Finally,
    Throw,
    New,
    Declare,
    Namespace,
    Class,
    Interface,
    Trait,
    Extends,
    Implements,
    Public,
    Protected,
    Private,
    Static,
    Abstract,
    Final,
    Readonly,
    Enum,
    Match,
    Fn,
    Const,
    Global,
    List,
    Clone,
    InstanceOf,
    Yield,
    Include,
    IncludeOnce,
    Require,
    RequireOnce,
    MagicDir,
    MagicFile,
    MagicLine,
    LogicalAndWord,
    LogicalOrWord,
    LogicalXorWord,
    // Literals & identifiers
    Int(i64),
    Float(f64),
    Bytes(Vec<u8>),
    InterpolatedString(Vec<StringPart>),
    Variable(Vec<u8>),
    Ident(Vec<u8>),
    // Operators & punctuation
    Assign,           // =
    FatArrow,         // =>
    Arrow,            // ->
    NullsafeArrow,    // ?->
    QuestionQuestion, // ??
    CoalesceAssign,   // ??=
    HashLBracket,     // #[
    DoubleColon,      // ::
    PlusAssign,       // +=
    MinusAssign,      // -=
    StarAssign,       // *=
    SlashAssign,      // /=
    PercentAssign,    // %=
    DotAssign,        // .=
    Pow,              // **
    PowAssign,        // **=
    AmpAssign,        // &=
    PipeAssign,       // |=
    CaretAssign,      // ^=
    ShiftLeftAssign,  // <<=
    ShiftRightAssign, // >>=
    PipeArrow,        // |>
    Dollar,           // $ (dynamic variable name)
    ShiftLeft,        // <<
    ShiftRight,       // >>
    Spaceship,        // <=>
    Caret,            // ^
    Tilde,            // ~
    Plus,             // +
    Minus,            // -
    Star,             // *
    Slash,            // /
    Percent,          // %
    Dot,              // .
    Ellipsis,         // ...
    PlusPlus,         // ++
    MinusMinus,       // --
    EqEq,             // ==
    NotEq,            // != or <>
    EqEqEq,           // ===
    NotEqEq,          // !==
    Lt,               // <
    Lte,              // <=
    Gt,               // >
    Gte,              // >=
    AndAnd,           // &&
    OrOr,             // ||
    Amp,              // &
    Pipe,             // |
    Bang,             // !
    Question,         // ?
    Colon,            // :
    At,               // @
    Backslash,        // \
    LParen,           // (
    RParen,           // )
    LBrace,           // {
    RBrace,           // }
    LBracket,         // [
    RBracket,         // ]
    Comma,            // ,
    Semicolon,        // ;
    CloseTag,         // ?>
    Eof,
}

impl TokenKind {
    pub fn display_for_error(&self) -> String {
        match self {
            Self::InlineHtml(_) => "inline HTML".to_string(),
            Self::Echo => "token \"echo\"".to_string(),
            Self::True => "identifier \"true\"".to_string(),
            Self::False => "identifier \"false\"".to_string(),
            Self::Null => "identifier \"null\"".to_string(),
            Self::If => "token \"if\"".to_string(),
            Self::ElseIf => "token \"elseif\"".to_string(),
            Self::Else => "token \"else\"".to_string(),
            Self::While => "token \"while\"".to_string(),
            Self::Do => "token \"do\"".to_string(),
            Self::For => "token \"for\"".to_string(),
            Self::Foreach => "token \"foreach\"".to_string(),
            Self::As => "token \"as\"".to_string(),
            Self::Switch => "token \"switch\"".to_string(),
            Self::Case => "token \"case\"".to_string(),
            Self::Default => "token \"default\"".to_string(),
            Self::Break => "token \"break\"".to_string(),
            Self::Continue => "token \"continue\"".to_string(),
            Self::Exit => "token \"exit\"".to_string(),
            Self::Array => "token \"array\"".to_string(),
            Self::Unset => "token \"unset\"".to_string(),
            Self::Isset => "token \"isset\"".to_string(),
            Self::Empty => "token \"empty\"".to_string(),
            Self::Function => "token \"function\"".to_string(),
            Self::Use => "token \"use\"".to_string(),
            Self::Return => "token \"return\"".to_string(),
            Self::Try => "token \"try\"".to_string(),
            Self::Catch => "token \"catch\"".to_string(),
            Self::Finally => "token \"finally\"".to_string(),
            Self::Throw => "token \"throw\"".to_string(),
            Self::New => "token \"new\"".to_string(),
            Self::Declare => "token \"declare\"".to_string(),
            Self::Namespace => "token \"namespace\"".to_string(),
            Self::Class => "token \"class\"".to_string(),
            Self::Interface => "token \"interface\"".to_string(),
            Self::Trait => "token \"trait\"".to_string(),
            Self::Extends => "token \"extends\"".to_string(),
            Self::Implements => "token \"implements\"".to_string(),
            Self::Public => "token \"public\"".to_string(),
            Self::Protected => "token \"protected\"".to_string(),
            Self::Private => "token \"private\"".to_string(),
            Self::Static => "token \"static\"".to_string(),
            Self::Abstract => "token \"abstract\"".to_string(),
            Self::Final => "token \"final\"".to_string(),
            Self::Readonly => "token \"readonly\"".to_string(),
            Self::Enum => "token \"enum\"".to_string(),
            Self::Match => "token \"match\"".to_string(),
            Self::Fn => "token \"fn\"".to_string(),
            Self::Const => "token \"const\"".to_string(),
            Self::Global => "token \"global\"".to_string(),
            Self::List => "token \"list\"".to_string(),
            Self::Clone => "token \"clone\"".to_string(),
            Self::InstanceOf => "token \"instanceof\"".to_string(),
            Self::Yield => "token \"yield\"".to_string(),
            Self::Include => "token \"include\"".to_string(),
            Self::IncludeOnce => "token \"include_once\"".to_string(),
            Self::Require => "token \"require\"".to_string(),
            Self::RequireOnce => "token \"require_once\"".to_string(),
            Self::MagicDir => "token \"__DIR__\"".to_string(),
            Self::MagicFile => "token \"__FILE__\"".to_string(),
            Self::MagicLine => "token \"__LINE__\"".to_string(),
            Self::LogicalAndWord => "token \"and\"".to_string(),
            Self::LogicalOrWord => "token \"or\"".to_string(),
            Self::LogicalXorWord => "token \"xor\"".to_string(),
            Self::Int(n) => format!("integer \"{n}\""),
            Self::Float(f) => format!("floating-point number \"{f}\""),
            Self::Bytes(_) | Self::InterpolatedString(_) => "string literal".to_string(),
            Self::Variable(name) => {
                format!("variable \"${}\"", String::from_utf8_lossy(name))
            }
            Self::Ident(name) => format!("identifier \"{}\"", String::from_utf8_lossy(name)),
            Self::Assign => "token \"=\"".to_string(),
            Self::FatArrow => "token \"=>\"".to_string(),
            Self::Arrow => "token \"->\"".to_string(),
            Self::NullsafeArrow => "token \"?->\"".to_string(),
            Self::QuestionQuestion => "token \"??\"".to_string(),
            Self::CoalesceAssign => "token \"??=\"".to_string(),
            Self::HashLBracket => "token \"#[\"".to_string(),
            Self::DoubleColon => "token \"::\"".to_string(),
            Self::PlusAssign => "token \"+=\"".to_string(),
            Self::MinusAssign => "token \"-=\"".to_string(),
            Self::StarAssign => "token \"*=\"".to_string(),
            Self::SlashAssign => "token \"/=\"".to_string(),
            Self::PercentAssign => "token \"%=\"".to_string(),
            Self::DotAssign => "token \".=\"".to_string(),
            Self::Pow => "token \"**\"".to_string(),
            Self::PowAssign => "token \"**=\"".to_string(),
            Self::AmpAssign => "token \"&=\"".to_string(),
            Self::PipeAssign => "token \"|=\"".to_string(),
            Self::CaretAssign => "token \"^=\"".to_string(),
            Self::ShiftLeftAssign => "token \"<<=\"".to_string(),
            Self::ShiftRightAssign => "token \">>=\"".to_string(),
            Self::PipeArrow => "token \"|>\"".to_string(),
            Self::Dollar => "token \"$\"".to_string(),
            Self::ShiftLeft => "token \"<<\"".to_string(),
            Self::ShiftRight => "token \">>\"".to_string(),
            Self::Spaceship => "token \"<=>\"".to_string(),
            Self::Caret => "token \"^\"".to_string(),
            Self::Tilde => "token \"~\"".to_string(),
            Self::Plus => "token \"+\"".to_string(),
            Self::Minus => "token \"-\"".to_string(),
            Self::Star => "token \"*\"".to_string(),
            Self::Slash => "token \"/\"".to_string(),
            Self::Percent => "token \"%\"".to_string(),
            Self::Dot => "token \".\"".to_string(),
            Self::Ellipsis => "token \"...\"".to_string(),
            Self::PlusPlus => "token \"++\"".to_string(),
            Self::MinusMinus => "token \"--\"".to_string(),
            Self::EqEq => "token \"==\"".to_string(),
            Self::NotEq => "token \"!=\"".to_string(),
            Self::EqEqEq => "token \"===\"".to_string(),
            Self::NotEqEq => "token \"!==\"".to_string(),
            Self::Lt => "token \"<\"".to_string(),
            Self::Lte => "token \"<=\"".to_string(),
            Self::Gt => "token \">\"".to_string(),
            Self::Gte => "token \">=\"".to_string(),
            Self::AndAnd => "token \"&&\"".to_string(),
            Self::OrOr => "token \"||\"".to_string(),
            Self::Amp => "token \"&\"".to_string(),
            Self::Pipe => "token \"|\"".to_string(),
            Self::Bang => "token \"!\"".to_string(),
            Self::Question => "token \"?\"".to_string(),
            Self::Colon => "token \":\"".to_string(),
            Self::At => "token \"@\"".to_string(),
            Self::Backslash => "token \"\\\"".to_string(),
            Self::LParen => "token \"(\"".to_string(),
            Self::RParen => "token \")\"".to_string(),
            Self::LBrace => "token \"{\"".to_string(),
            Self::RBrace => "token \"}\"".to_string(),
            Self::LBracket => "token \"[\"".to_string(),
            Self::RBracket => "token \"]\"".to_string(),
            Self::Comma => "token \",\"".to_string(),
            Self::Semicolon => "token \";\"".to_string(),
            Self::CloseTag => "token \"?>\"".to_string(),
            Self::Eof => "end of file".to_string(),
        }
    }
}

/// Lex raw PHP bytes into a token stream without requiring UTF-8 validity.
pub fn lex(source: &SourceFile) -> Result<Vec<Token>, Diagnostic> {
    let mut lexer = Lexer {
        source,
        bytes: source.bytes(),
        pos: 0,
        in_php: false,
        nesting: 0,
    };
    lexer.lex_all()
}

const MAX_STRING_NESTING: usize = 64;

/// Where a template string ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Template {
    Quoted,
    Heredoc { end: usize, indent: usize },
}

fn finish_template(mut parts: Vec<StringPart>, buf: Vec<u8>) -> TokenKind {
    if parts.is_empty() {
        return TokenKind::Bytes(buf);
    }
    if !buf.is_empty() {
        parts.push(StringPart::Literal(buf));
    }
    TokenKind::InterpolatedString(parts)
}

/// Append the UTF-8 encoding of a code point. Like PHP, also encodes surrogates.
fn push_code_point(out: &mut Vec<u8>, code: u32) -> bool {
    let tail = |shift: u32| 0x80 | ((code >> shift) & 0x3f) as u8;
    match code {
        0..=0x7f => out.push(code as u8),
        0x80..=0x7ff => out.extend([0xc0 | (code >> 6) as u8, tail(0)]),
        0x800..=0xffff => out.extend([0xe0 | (code >> 12) as u8, tail(6), tail(0)]),
        0x1_0000..=0x10_ffff => {
            out.extend([0xf0 | (code >> 18) as u8, tail(12), tail(6), tail(0)]);
        }
        _ => return false,
    }
    true
}

struct Lexer<'a> {
    source: &'a SourceFile,
    bytes: &'a [u8],
    pos: usize,
    in_php: bool,
    /// Strings inside expressions inside strings.
    nesting: usize,
}

impl<'a> Lexer<'a> {
    fn lex_all(&mut self) -> Result<Vec<Token>, Diagnostic> {
        // Strip POSIX shebang (`#!/usr/bin/env php\n`) at byte 0 just like PHP CLI.
        if self.bytes.starts_with(b"#!") {
            while self.pos < self.bytes.len() {
                let ch = self.bytes[self.pos];
                self.pos += 1;
                if ch == b'\n' {
                    break;
                }
            }
        }
        let mut tokens = Vec::new();
        while self.pos < self.bytes.len() {
            if !self.in_php {
                self.lex_inline_html(&mut tokens);
            } else {
                self.skip_ws_and_comments()?;
                if self.pos >= self.bytes.len() {
                    break;
                }
                if self.starts_with(b"?>") {
                    let start = self.pos;
                    self.pos += 2;
                    if self.starts_with(b"\r\n") {
                        self.pos += 2;
                    } else if matches!(self.peek(), Some(b'\n' | b'\r')) {
                        self.pos += 1;
                    }
                    tokens.push(Token {
                        kind: TokenKind::CloseTag,
                        span: Span::new(start, self.pos),
                    });
                    self.in_php = false;
                    continue;
                }
                let tok = self.lex_php_token()?;
                let halt = matches!(&tok.kind, TokenKind::Ident(n)
                    if n.eq_ignore_ascii_case(b"__halt_compiler"));
                tokens.push(tok);
                if halt {
                    // Everything after `__halt_compiler();` is data.
                    self.lex_halt(&mut tokens)?;
                    break;
                }
            }
        }
        tokens.push(Token {
            kind: TokenKind::Eof,
            span: Span::new(self.bytes.len(), self.bytes.len()),
        });
        Ok(tokens)
    }

    /// `();` or `()?>` after `__halt_compiler`. The closing token's end is the data offset.
    fn lex_halt(&mut self, tokens: &mut Vec<Token>) -> Result<(), Diagnostic> {
        for expected in [b"(".as_slice(), b")", b";"] {
            self.skip_ws_and_comments()?;
            if !self.starts_with(expected) && !(expected == b";" && self.starts_with(b"?>")) {
                return Err(self.parse_error(
                    "syntax error, unexpected token after __halt_compiler",
                    self.pos,
                ));
            }
            let start = self.pos;
            self.pos += if self.starts_with(b"?>") { 2 } else { 1 };
            if expected == b";" {
                if self.bytes[start] == b'?' && self.peek() == Some(b'\n') {
                    self.pos += 1;
                }
                tokens.push(Token {
                    kind: TokenKind::Semicolon,
                    span: Span::new(start, self.pos),
                });
            }
        }
        Ok(())
    }

    fn lex_inline_html(&mut self, tokens: &mut Vec<Token>) {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            if let Some((tag_len, is_short_echo)) = self.match_open_tag() {
                if self.pos > start {
                    tokens.push(Token {
                        kind: TokenKind::InlineHtml(self.bytes[start..self.pos].to_vec()),
                        span: Span::new(start, self.pos),
                    });
                }
                let tag_start = self.pos;
                self.pos += tag_len;
                self.in_php = true;
                if is_short_echo {
                    tokens.push(Token {
                        kind: TokenKind::Echo,
                        span: Span::new(tag_start, self.pos),
                    });
                }
                return;
            }
            self.pos += 1;
        }
        if self.pos > start {
            tokens.push(Token {
                kind: TokenKind::InlineHtml(self.bytes[start..self.pos].to_vec()),
                span: Span::new(start, self.pos),
            });
        }
    }

    fn match_open_tag(&self) -> Option<(usize, bool)> {
        let rest = &self.bytes[self.pos..];
        if rest.len() >= 3 && rest[0] == b'<' && rest[1] == b'?' && rest[2] == b'=' {
            return Some((3, true));
        }
        if rest.len() < 5 {
            return None;
        }
        if rest[0] == b'<'
            && rest[1] == b'?'
            && rest[2].eq_ignore_ascii_case(&b'p')
            && rest[3].eq_ignore_ascii_case(&b'h')
            && rest[4].eq_ignore_ascii_case(&b'p')
        {
            match rest.get(5) {
                None => Some((5, false)),
                Some(b'\r') if rest.get(6) == Some(&b'\n') => Some((7, false)),
                Some(b' ' | b'\t' | b'\n' | b'\r') => Some((6, false)),
                _ => None,
            }
        } else {
            None
        }
    }

    fn skip_ws_and_comments(&mut self) -> Result<(), Diagnostic> {
        loop {
            while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
                self.pos += 1;
            }
            if self.starts_with(b"//") || self.starts_with(b"#") {
                if self.starts_with(b"#[") {
                    break;
                }
                while self.pos < self.bytes.len() {
                    if self.bytes[self.pos] == b'\n' {
                        self.pos += 1;
                        break;
                    }
                    if self.starts_with(b"?>") {
                        break;
                    }
                    self.pos += 1;
                }
                continue;
            }
            if self.starts_with(b"/*") {
                let start = self.pos;
                self.pos += 2;
                let mut closed = false;
                while self.pos + 1 < self.bytes.len() {
                    if self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/' {
                        self.pos += 2;
                        closed = true;
                        break;
                    }
                    self.pos += 1;
                }
                if !closed {
                    return Err(self.parse_error("Unterminated comment", start));
                }
                continue;
            }
            break;
        }
        Ok(())
    }

    fn lex_php_token(&mut self) -> Result<Token, Diagnostic> {
        let start = self.pos;
        let b = self.bytes[self.pos];
        let kind = match b {
            b'=' => {
                if self.starts_with(b"===") {
                    self.pos += 3;
                    TokenKind::EqEqEq
                } else if self.starts_with(b"==") {
                    self.pos += 2;
                    TokenKind::EqEq
                } else if self.starts_with(b"=>") {
                    self.pos += 2;
                    TokenKind::FatArrow
                } else {
                    self.pos += 1;
                    TokenKind::Assign
                }
            }
            b'!' => {
                if self.starts_with(b"!==") {
                    self.pos += 3;
                    TokenKind::NotEqEq
                } else if self.starts_with(b"!=") {
                    self.pos += 2;
                    TokenKind::NotEq
                } else {
                    self.pos += 1;
                    TokenKind::Bang
                }
            }
            b'+' => {
                if self.starts_with(b"++") {
                    self.pos += 2;
                    TokenKind::PlusPlus
                } else if self.starts_with(b"+=") {
                    self.pos += 2;
                    TokenKind::PlusAssign
                } else {
                    self.pos += 1;
                    TokenKind::Plus
                }
            }
            b'-' => {
                if self.starts_with(b"->") {
                    self.pos += 2;
                    TokenKind::Arrow
                } else if self.starts_with(b"--") {
                    self.pos += 2;
                    TokenKind::MinusMinus
                } else if self.starts_with(b"-=") {
                    self.pos += 2;
                    TokenKind::MinusAssign
                } else {
                    self.pos += 1;
                    TokenKind::Minus
                }
            }
            b':' => {
                if self.starts_with(b"::") {
                    self.pos += 2;
                    TokenKind::DoubleColon
                } else {
                    self.pos += 1;
                    TokenKind::Colon
                }
            }
            b'*' => {
                if self.starts_with(b"**=") {
                    self.pos += 3;
                    TokenKind::PowAssign
                } else if self.starts_with(b"**") {
                    self.pos += 2;
                    TokenKind::Pow
                } else if self.starts_with(b"*=") {
                    self.pos += 2;
                    TokenKind::StarAssign
                } else {
                    self.pos += 1;
                    TokenKind::Star
                }
            }
            b'/' => {
                if self.starts_with(b"/=") {
                    self.pos += 2;
                    TokenKind::SlashAssign
                } else {
                    self.pos += 1;
                    TokenKind::Slash
                }
            }
            b'%' => {
                if self.starts_with(b"%=") {
                    self.pos += 2;
                    TokenKind::PercentAssign
                } else {
                    self.pos += 1;
                    TokenKind::Percent
                }
            }
            b'.' if matches!(self.peek_at(1), Some(b'0'..=b'9')) => return self.lex_number(),
            b'.' => {
                if self.starts_with(b"...") {
                    self.pos += 3;
                    TokenKind::Ellipsis
                } else if self.starts_with(b".=") {
                    self.pos += 2;
                    TokenKind::DotAssign
                } else {
                    self.pos += 1;
                    TokenKind::Dot
                }
            }
            b'<' => {
                if self.starts_with(b"<<<") {
                    return self.lex_heredoc_or_nowdoc();
                } else if self.starts_with(b"<=>") {
                    self.pos += 3;
                    TokenKind::Spaceship
                } else if self.starts_with(b"<<=") {
                    self.pos += 3;
                    TokenKind::ShiftLeftAssign
                } else if self.starts_with(b"<<") {
                    self.pos += 2;
                    TokenKind::ShiftLeft
                } else if self.starts_with(b"<=") {
                    self.pos += 2;
                    TokenKind::Lte
                } else if self.starts_with(b"<>") {
                    self.pos += 2;
                    TokenKind::NotEq
                } else {
                    self.pos += 1;
                    TokenKind::Lt
                }
            }
            b'>' => {
                if self.starts_with(b">>=") {
                    self.pos += 3;
                    TokenKind::ShiftRightAssign
                } else if self.starts_with(b">>") {
                    self.pos += 2;
                    TokenKind::ShiftRight
                } else if self.starts_with(b">=") {
                    self.pos += 2;
                    TokenKind::Gte
                } else {
                    self.pos += 1;
                    TokenKind::Gt
                }
            }
            b'&' => {
                if self.starts_with(b"&&") {
                    self.pos += 2;
                    TokenKind::AndAnd
                } else if self.starts_with(b"&=") {
                    self.pos += 2;
                    TokenKind::AmpAssign
                } else {
                    self.pos += 1;
                    TokenKind::Amp
                }
            }
            b'|' => {
                if self.starts_with(b"||") {
                    self.pos += 2;
                    TokenKind::OrOr
                } else if self.starts_with(b"|>") {
                    self.pos += 2;
                    TokenKind::PipeArrow
                } else if self.starts_with(b"|=") {
                    self.pos += 2;
                    TokenKind::PipeAssign
                } else {
                    self.pos += 1;
                    TokenKind::Pipe
                }
            }
            b'^' => {
                if self.starts_with(b"^=") {
                    self.pos += 2;
                    TokenKind::CaretAssign
                } else {
                    self.pos += 1;
                    TokenKind::Caret
                }
            }
            b'~' => {
                self.pos += 1;
                TokenKind::Tilde
            }
            b'?' => {
                if self.starts_with(b"?->") {
                    self.pos += 3;
                    TokenKind::NullsafeArrow
                } else if self.starts_with(b"??=") {
                    self.pos += 3;
                    TokenKind::CoalesceAssign
                } else if self.starts_with(b"??") {
                    self.pos += 2;
                    TokenKind::QuestionQuestion
                } else {
                    self.pos += 1;
                    TokenKind::Question
                }
            }
            b'#' if self.starts_with(b"#[") => {
                self.pos += 2;
                TokenKind::HashLBracket
            }
            b'@' => {
                self.pos += 1;
                TokenKind::At
            }
            b'\\' => {
                self.pos += 1;
                TokenKind::Backslash
            }
            b'(' => {
                self.pos += 1;
                TokenKind::LParen
            }
            b')' => {
                self.pos += 1;
                TokenKind::RParen
            }
            b'{' => {
                self.pos += 1;
                TokenKind::LBrace
            }
            b'}' => {
                self.pos += 1;
                TokenKind::RBrace
            }
            b'[' => {
                self.pos += 1;
                TokenKind::LBracket
            }
            b']' => {
                self.pos += 1;
                TokenKind::RBracket
            }
            b',' => {
                self.pos += 1;
                TokenKind::Comma
            }
            b';' => {
                self.pos += 1;
                TokenKind::Semicolon
            }
            b'"' => return self.lex_double_quoted_string(),
            b'\'' => return self.lex_single_quoted_string(),
            b'$' => return self.lex_variable(),
            b'0'..=b'9' => return self.lex_number(),
            c if is_ident_start(c) => return Ok(self.lex_ident_or_keyword()),
            other => {
                return Err(self.parse_error(
                    format!("syntax error, unexpected character 0x{other:02x}"),
                    start,
                ));
            }
        };
        Ok(Token {
            kind,
            span: Span::new(start, self.pos),
        })
    }

    fn lex_variable(&mut self) -> Result<Token, Diagnostic> {
        let start = self.pos;
        self.pos += 1;
        let name_start = self.pos;
        match self.peek() {
            Some(c) if is_ident_start(c) => {
                self.pos += 1;
                while matches!(self.peek(), Some(c) if is_ident_continue(c)) {
                    self.pos += 1;
                }
                Ok(Token {
                    kind: TokenKind::Variable(self.bytes[name_start..self.pos].to_vec()),
                    span: Span::new(start, self.pos),
                })
            }
            _ => Ok(Token {
                kind: TokenKind::Dollar,
                span: Span::new(start, self.pos),
            }),
        }
    }

    fn lex_ident_or_keyword(&mut self) -> Token {
        let start = self.pos;
        self.pos += 1;
        while matches!(self.peek(), Some(c) if is_ident_continue(c)) {
            self.pos += 1;
        }
        let slice = &self.bytes[start..self.pos];
        let kind = if slice.eq_ignore_ascii_case(b"echo") {
            TokenKind::Echo
        } else if slice.eq_ignore_ascii_case(b"true") {
            TokenKind::True
        } else if slice.eq_ignore_ascii_case(b"false") {
            TokenKind::False
        } else if slice.eq_ignore_ascii_case(b"null") {
            TokenKind::Null
        } else if slice.eq_ignore_ascii_case(b"if") {
            TokenKind::If
        } else if slice.eq_ignore_ascii_case(b"elseif") {
            TokenKind::ElseIf
        } else if slice.eq_ignore_ascii_case(b"else") {
            TokenKind::Else
        } else if slice.eq_ignore_ascii_case(b"while") {
            TokenKind::While
        } else if slice.eq_ignore_ascii_case(b"do") {
            TokenKind::Do
        } else if slice.eq_ignore_ascii_case(b"for") {
            TokenKind::For
        } else if slice.eq_ignore_ascii_case(b"foreach") {
            TokenKind::Foreach
        } else if slice.eq_ignore_ascii_case(b"as") {
            TokenKind::As
        } else if slice.eq_ignore_ascii_case(b"switch") {
            TokenKind::Switch
        } else if slice.eq_ignore_ascii_case(b"case") {
            TokenKind::Case
        } else if slice.eq_ignore_ascii_case(b"default") {
            TokenKind::Default
        } else if slice.eq_ignore_ascii_case(b"break") {
            TokenKind::Break
        } else if slice.eq_ignore_ascii_case(b"continue") {
            TokenKind::Continue
        } else if slice.eq_ignore_ascii_case(b"exit") || slice.eq_ignore_ascii_case(b"die") {
            TokenKind::Exit
        } else if slice.eq_ignore_ascii_case(b"array") {
            TokenKind::Array
        } else if slice.eq_ignore_ascii_case(b"unset") {
            TokenKind::Unset
        } else if slice.eq_ignore_ascii_case(b"isset") {
            TokenKind::Isset
        } else if slice.eq_ignore_ascii_case(b"empty") {
            TokenKind::Empty
        } else if slice.eq_ignore_ascii_case(b"function") {
            TokenKind::Function
        } else if slice.eq_ignore_ascii_case(b"use") {
            TokenKind::Use
        } else if slice.eq_ignore_ascii_case(b"return") {
            TokenKind::Return
        } else if slice.eq_ignore_ascii_case(b"try") {
            TokenKind::Try
        } else if slice.eq_ignore_ascii_case(b"catch") {
            TokenKind::Catch
        } else if slice.eq_ignore_ascii_case(b"finally") {
            TokenKind::Finally
        } else if slice.eq_ignore_ascii_case(b"throw") {
            TokenKind::Throw
        } else if slice.eq_ignore_ascii_case(b"new") {
            TokenKind::New
        } else if slice.eq_ignore_ascii_case(b"declare") {
            TokenKind::Declare
        } else if slice.eq_ignore_ascii_case(b"namespace") {
            TokenKind::Namespace
        } else if slice.eq_ignore_ascii_case(b"class") {
            TokenKind::Class
        } else if slice.eq_ignore_ascii_case(b"interface") {
            TokenKind::Interface
        } else if slice.eq_ignore_ascii_case(b"trait") {
            TokenKind::Trait
        } else if slice.eq_ignore_ascii_case(b"extends") {
            TokenKind::Extends
        } else if slice.eq_ignore_ascii_case(b"implements") {
            TokenKind::Implements
        } else if slice.eq_ignore_ascii_case(b"public") {
            TokenKind::Public
        } else if slice.eq_ignore_ascii_case(b"protected") {
            TokenKind::Protected
        } else if slice.eq_ignore_ascii_case(b"private") {
            TokenKind::Private
        } else if slice.eq_ignore_ascii_case(b"static") {
            TokenKind::Static
        } else if slice.eq_ignore_ascii_case(b"abstract") {
            TokenKind::Abstract
        } else if slice.eq_ignore_ascii_case(b"final") {
            TokenKind::Final
        } else if slice.eq_ignore_ascii_case(b"readonly") {
            TokenKind::Readonly
        } else if slice.eq_ignore_ascii_case(b"enum") {
            TokenKind::Enum
        } else if slice.eq_ignore_ascii_case(b"match") {
            TokenKind::Match
        } else if slice.eq_ignore_ascii_case(b"fn") {
            TokenKind::Fn
        } else if slice.eq_ignore_ascii_case(b"const") {
            TokenKind::Const
        } else if slice.eq_ignore_ascii_case(b"global") {
            TokenKind::Global
        } else if slice.eq_ignore_ascii_case(b"list") {
            TokenKind::List
        } else if slice.eq_ignore_ascii_case(b"clone") {
            TokenKind::Clone
        } else if slice.eq_ignore_ascii_case(b"instanceof") {
            TokenKind::InstanceOf
        } else if slice.eq_ignore_ascii_case(b"yield") {
            TokenKind::Yield
        } else if slice.eq_ignore_ascii_case(b"include") {
            TokenKind::Include
        } else if slice.eq_ignore_ascii_case(b"include_once") {
            TokenKind::IncludeOnce
        } else if slice.eq_ignore_ascii_case(b"require") {
            TokenKind::Require
        } else if slice.eq_ignore_ascii_case(b"require_once") {
            TokenKind::RequireOnce
        } else if slice.eq_ignore_ascii_case(b"__dir__") {
            TokenKind::MagicDir
        } else if slice.eq_ignore_ascii_case(b"__file__") {
            TokenKind::MagicFile
        } else if slice.eq_ignore_ascii_case(b"__line__") {
            TokenKind::MagicLine
        } else if slice.eq_ignore_ascii_case(b"and") {
            TokenKind::LogicalAndWord
        } else if slice.eq_ignore_ascii_case(b"or") {
            TokenKind::LogicalOrWord
        } else if slice.eq_ignore_ascii_case(b"xor") {
            TokenKind::LogicalXorWord
        } else {
            TokenKind::Ident(slice.to_vec())
        };
        Token {
            kind,
            span: Span::new(start, self.pos),
        }
    }

    fn lex_number(&mut self) -> Result<Token, Diagnostic> {
        let start = self.pos;
        if self.bytes[start] == b'0' && self.pos + 1 < self.bytes.len() {
            let next = self.bytes[self.pos + 1];
            if matches!(next, b'x' | b'X' | b'b' | b'B' | b'o' | b'O') {
                self.pos += 2;
                let radix = match next {
                    b'x' | b'X' => 16,
                    b'b' | b'B' => 2,
                    _ => 8,
                };
                let dstart = self.pos;
                while matches!(
                    self.peek(),
                    Some(b'0'..=b'9' | b'a'..=b'f' | b'A'..=b'F' | b'_')
                ) {
                    self.pos += 1;
                }
                let cleaned: String = self.bytes[dstart..self.pos]
                    .iter()
                    .filter(|&&b| b != b'_')
                    .map(|&b| b as char)
                    .collect();
                if let Ok(u) = u64::from_str_radix(&cleaned, radix) {
                    let kind = if u <= i64::MAX as u64 {
                        TokenKind::Int(u as i64)
                    } else {
                        TokenKind::Float(u as f64)
                    };
                    return Ok(Token {
                        kind,
                        span: Span::new(start, self.pos),
                    });
                }
            }
        }
        while matches!(self.peek(), Some(b'0'..=b'9' | b'_')) {
            self.pos += 1;
        }
        let mut is_float = false;
        // `1.5` and `1.`, but not the start of `1...$x` or `1 . $x`.
        if self.peek() == Some(b'.')
            && self.peek_at(1) != Some(b'.')
            && self.peek_at(1) != Some(b'=')
        {
            is_float = true;
            self.pos += 1;
            while matches!(self.peek(), Some(b'0'..=b'9' | b'_')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            let mut look = 1;
            if matches!(self.peek_at(look), Some(b'+' | b'-')) {
                look += 1;
            }
            if matches!(self.peek_at(look), Some(b'0'..=b'9')) {
                is_float = true;
                self.pos += look;
                while matches!(self.peek(), Some(b'0'..=b'9' | b'_')) {
                    self.pos += 1;
                }
            }
        }
        let cleaned: Vec<u8> = self.bytes[start..self.pos]
            .iter()
            .copied()
            .filter(|&b| b != b'_')
            .collect();
        let text = std::str::from_utf8(&cleaned)
            .map_err(|_| self.parse_error("syntax error, invalid numeric literal", start))?;
        if !is_float
            && text.len() > 1
            && text.starts_with('0')
            && text.bytes().all(|b| (b'0'..=b'7').contains(&b))
            && let Ok(n) = i64::from_str_radix(&text[1..], 8)
        {
            return Ok(Token {
                kind: TokenKind::Int(n),
                span: Span::new(start, self.pos),
            });
        }
        if !is_float && let Ok(n) = text.parse::<i64>() {
            return Ok(Token {
                kind: TokenKind::Int(n),
                span: Span::new(start, self.pos),
            });
        }
        let f = text
            .parse::<f64>()
            .map_err(|_| self.parse_error("syntax error, invalid numeric literal", start))?;
        Ok(Token {
            kind: TokenKind::Float(f),
            span: Span::new(start, self.pos),
        })
    }

    fn lex_heredoc_or_nowdoc(&mut self) -> Result<Token, Diagnostic> {
        let start = self.pos;
        self.pos += 3; // consume `<<<`
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
        let quote = match self.peek() {
            Some(b'\'') => {
                self.pos += 1;
                Some(b'\'')
            }
            Some(b'"') => {
                self.pos += 1;
                Some(b'"')
            }
            _ => None,
        };
        let label_start = self.pos;
        while matches!(self.peek(), Some(c) if is_ident_continue(c)) {
            self.pos += 1;
        }
        let label = self.bytes[label_start..self.pos].to_vec();
        if label.is_empty() {
            return Err(self.parse_error("syntax error, invalid heredoc label", start));
        }
        if let Some(q) = quote {
            if self.peek() == Some(q) {
                self.pos += 1;
            } else {
                return Err(self.parse_error("syntax error, unterminated heredoc label", start));
            }
        }
        if self.starts_with(b"\r\n") {
            self.pos += 2;
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
        } else {
            return Err(
                self.parse_error("syntax error, expected newline after heredoc label", start)
            );
        }

        // Find the closing label: the first line that starts with it after optional indentation.
        let body = self.pos;
        let mut line_start = body;
        let (body_end, indent) = loop {
            let rest = &self.bytes[line_start..];
            let indent = rest
                .iter()
                .take_while(|b| matches!(b, b' ' | b'\t'))
                .count();
            if let Some(after) = rest[indent..].strip_prefix(&label[..])
                && !after.first().is_some_and(|b| is_ident_continue(*b))
            {
                self.pos = line_start + indent + label.len();
                // The line break before the label is not part of the text.
                let mut end = line_start.max(body);
                if end > body {
                    end -= 1;
                    if end > body && self.bytes[end - 1] == b'\r' {
                        end -= 1;
                    }
                }
                break (end, indent);
            }
            match rest.iter().position(|b| *b == b'\n') {
                Some(n) => line_start += n + 1,
                None => {
                    return Err(
                        self.parse_error("syntax error, unterminated heredoc/nowdoc", start)
                    );
                }
            }
        };
        let after_label = self.pos;
        self.pos = body;
        let heredoc = Template::Heredoc {
            end: body_end,
            indent,
        };
        let kind = if quote == Some(b'\'') {
            let mut text = Vec::new();
            self.skip_indent(indent, body_end)?;
            while self.pos < body_end {
                let b = self.bytes[self.pos];
                self.pos += 1;
                text.push(b);
                if b == b'\n' {
                    self.skip_indent(indent, body_end)?;
                }
            }
            TokenKind::Bytes(text)
        } else {
            self.lex_template(heredoc, start)?
        };
        self.pos = after_label;
        Ok(Token {
            kind,
            span: Span::new(start, self.pos),
        })
    }

    /// Skip the indentation of a heredoc line, given by its closing label.
    fn skip_indent(&mut self, indent: usize, end: usize) -> Result<(), Diagnostic> {
        for _ in 0..indent {
            match self.peek().filter(|_| self.pos < end) {
                Some(b' ' | b'\t') => self.pos += 1,
                // Blank lines may be shorter.
                Some(b'\n' | b'\r') | None => break,
                Some(_) => {
                    return Err(self.parse_error(
                        format!("Invalid body indentation level (expecting an indentation level of at least {indent})"),
                        self.pos,
                    ));
                }
            }
        }
        Ok(())
    }

    fn lex_single_quoted_string(&mut self) -> Result<Token, Diagnostic> {
        let start = self.pos;
        self.pos += 1;
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'\'' {
                return Ok(Token {
                    kind: TokenKind::Bytes(out),
                    span: Span::new(start, self.pos),
                });
            }
            if b == b'\\' && self.pos < self.bytes.len() {
                let next = self.bytes[self.pos];
                if next == b'\'' || next == b'\\' {
                    out.push(next);
                    self.pos += 1;
                } else {
                    out.push(b'\\');
                }
            } else {
                out.push(b);
            }
        }
        Err(self.parse_error(
            "syntax error, unexpected end of file, expecting string terminator",
            start,
        ))
    }

    fn lex_double_quoted_string(&mut self) -> Result<Token, Diagnostic> {
        let start = self.pos;
        self.pos += 1;
        let kind = self.lex_template(Template::Quoted, start)?;
        Ok(Token {
            kind,
            span: Span::new(start, self.pos),
        })
    }

    /// Text with escapes and embedded variables, up to its terminator.
    fn lex_template(&mut self, template: Template, start: usize) -> Result<TokenKind, Diagnostic> {
        let mut parts: Vec<StringPart> = Vec::new();
        let mut buf = Vec::new();
        let limit = match template {
            Template::Quoted => self.bytes.len(),
            Template::Heredoc { end, indent } => {
                self.skip_indent(indent, end)?;
                end
            }
        };
        while self.pos < limit {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' && template == Template::Quoted {
                return Ok(finish_template(parts, buf));
            }
            let embedded = match (b, self.peek()) {
                (b'{', Some(b'$')) => Some(self.lex_embedded_expr()?),
                (b'$', Some(b'{')) => {
                    self.pos += 1;
                    Some(self.lex_dollar_brace()?)
                }
                (b'$', Some(c)) if is_ident_start(c) => Some(self.lex_simple_variable()?),
                _ => None,
            };
            if let Some(tokens) = embedded {
                if !buf.is_empty() {
                    parts.push(StringPart::Literal(std::mem::take(&mut buf)));
                }
                parts.push(StringPart::Expr(tokens));
                continue;
            }
            if b == b'\n'
                && let Template::Heredoc { end, indent } = template
            {
                buf.push(b);
                self.skip_indent(indent, end)?;
                continue;
            }
            if b == b'\\' && self.pos < limit {
                let esc = self.bytes[self.pos];
                match esc {
                    b'n' => {
                        buf.push(b'\n');
                        self.pos += 1;
                    }
                    b'r' => {
                        buf.push(b'\r');
                        self.pos += 1;
                    }
                    b't' => {
                        buf.push(b'\t');
                        self.pos += 1;
                    }
                    b'v' => {
                        buf.push(0x0b);
                        self.pos += 1;
                    }
                    b'e' => {
                        buf.push(0x1b);
                        self.pos += 1;
                    }
                    b'f' => {
                        buf.push(0x0c);
                        self.pos += 1;
                    }
                    b'\\' => {
                        buf.push(b'\\');
                        self.pos += 1;
                    }
                    b'"' if template == Template::Quoted => {
                        buf.push(b'"');
                        self.pos += 1;
                    }
                    b'$' => {
                        buf.push(b'$');
                        self.pos += 1;
                    }
                    b'x' => {
                        if let Some(d1) = self.peek_at(1).and_then(hex_digit) {
                            self.pos += 2;
                            let byte = if let Some(d2) = self.peek().and_then(hex_digit) {
                                self.pos += 1;
                                (d1 << 4) | d2
                            } else {
                                d1
                            };
                            buf.push(byte);
                        } else {
                            buf.push(b'\\');
                            buf.push(b'x');
                            self.pos += 1;
                        }
                    }
                    b'u' if self.peek_at(1) == Some(b'{') => {
                        let digits_at = self.pos + 2;
                        let len = self.bytes[digits_at..limit]
                            .iter()
                            .position(|b| *b == b'}')
                            .unwrap_or(0);
                        let digits = &self.bytes[digits_at..digits_at + len];
                        let code = std::str::from_utf8(digits)
                            .ok()
                            .filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()))
                            .and_then(|d| u32::from_str_radix(d, 16).ok());
                        let Some(code) = code else {
                            return Err(self
                                .parse_error("Invalid UTF-8 codepoint escape sequence", self.pos));
                        };
                        if !push_code_point(&mut buf, code) {
                            return Err(self.parse_error(
                                "Invalid UTF-8 codepoint escape sequence: Codepoint too large",
                                self.pos,
                            ));
                        }
                        self.pos = digits_at + len + 1;
                    }
                    b'0'..=b'7' => {
                        let mut val: u16 = 0;
                        for _ in 0..3 {
                            if let Some(c) = self.peek()
                                && (b'0'..=b'7').contains(&c)
                            {
                                val = (val << 3) | u16::from(c - b'0');
                                self.pos += 1;
                            } else {
                                break;
                            }
                        }
                        buf.push((val & 0xff) as u8);
                    }
                    other => {
                        buf.push(b'\\');
                        buf.push(other);
                        self.pos += 1;
                    }
                }
            } else {
                buf.push(b);
            }
        }
        match template {
            Template::Heredoc { .. } => Ok(finish_template(parts, buf)),
            Template::Quoted => Err(self.parse_error(
                "syntax error, unexpected end of file, expecting string terminator",
                start,
            )),
        }
    }

    fn eof_here(&self) -> Token {
        Token {
            kind: TokenKind::Eof,
            span: Span::new(self.pos, self.pos),
        }
    }

    /// Tokens up to the `}` that closes an embedded expression.
    fn lex_until_brace(&mut self, tokens: &mut Vec<Token>) -> Result<(), Diagnostic> {
        if self.nesting >= MAX_STRING_NESTING {
            return Err(self.parse_error("String interpolation is nested too deeply", self.pos));
        }
        self.nesting += 1;
        let mut depth = 0usize;
        loop {
            self.skip_ws_and_comments()?;
            if self.pos >= self.bytes.len() {
                return Err(self.parse_error("syntax error, unexpected end of file", self.pos));
            }
            let tok = self.lex_php_token()?;
            match tok.kind {
                TokenKind::LBrace => depth += 1,
                TokenKind::RBrace if depth == 0 => {
                    tokens.push(Token {
                        kind: TokenKind::Eof,
                        span: tok.span,
                    });
                    self.nesting -= 1;
                    return Ok(());
                }
                TokenKind::RBrace => depth -= 1,
                _ => {}
            }
            tokens.push(tok);
        }
    }

    /// `{$expr}`, after the brace.
    fn lex_embedded_expr(&mut self) -> Result<Vec<Token>, Diagnostic> {
        let mut tokens = Vec::new();
        self.lex_until_brace(&mut tokens)?;
        Ok(tokens)
    }

    /// `${name}` or `${name[expr]}`, after the brace.
    fn lex_dollar_brace(&mut self) -> Result<Vec<Token>, Diagnostic> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if is_ident_continue(c)) {
            self.pos += 1;
        }
        let name = self.bytes[start..self.pos].to_vec();
        if name.is_empty() || !matches!(self.peek(), Some(b'}' | b'[')) {
            // `${expr}`: a variable whose name is computed.
            self.pos = start;
            let span = Span::new(start, start);
            let mut tokens = vec![
                Token {
                    kind: TokenKind::Dollar,
                    span,
                },
                Token {
                    kind: TokenKind::LBrace,
                    span,
                },
            ];
            self.lex_until_brace(&mut tokens)?;
            let eof = tokens.pop().expect("terminated token list");
            tokens.push(Token {
                kind: TokenKind::RBrace,
                span: eof.span,
            });
            tokens.push(eof);
            return Ok(tokens);
        }
        let mut tokens = vec![Token {
            kind: TokenKind::Variable(name),
            span: Span::new(start, self.pos),
        }];
        self.lex_until_brace(&mut tokens)?;
        Ok(tokens)
    }

    /// `$name`, `$name[key]` or `$name->prop`, after the dollar sign.
    fn lex_simple_variable(&mut self) -> Result<Vec<Token>, Diagnostic> {
        let ident = |s: &mut Self| {
            let start = s.pos;
            while matches!(s.peek(), Some(c) if is_ident_continue(c)) {
                s.pos += 1;
            }
            (s.bytes[start..s.pos].to_vec(), Span::new(start, s.pos))
        };
        let (name, span) = ident(self);
        let mut tokens = vec![Token {
            kind: TokenKind::Variable(name),
            span,
        }];
        let arrow = if self.starts_with(b"?->") {
            Some((TokenKind::NullsafeArrow, 3))
        } else if self.starts_with(b"->") {
            Some((TokenKind::Arrow, 2))
        } else {
            None
        };
        if let Some((kind, len)) = arrow
            && self.peek_at(len).is_some_and(is_ident_start)
        {
            self.pos += len;
            tokens.push(Token { kind, span });
            let (prop, span) = ident(self);
            tokens.push(Token {
                kind: TokenKind::Ident(prop),
                span,
            });
        } else if self.peek() == Some(b'[') {
            self.pos += 1;
            let at = self.pos;
            let kind = match self.peek() {
                Some(b'$') if self.peek_at(1).is_some_and(is_ident_start) => {
                    self.pos += 1;
                    TokenKind::Variable(ident(self).0)
                }
                Some(c) if is_ident_start(c) => TokenKind::Bytes(ident(self).0),
                Some(b'-' | b'0'..=b'9') => {
                    self.pos += 1;
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.pos += 1;
                    }
                    // Decimal integers in canonical form become integer keys, as for any string.
                    TokenKind::Bytes(self.bytes[at..self.pos].to_vec())
                }
                _ => {
                    return Err(self.parse_error(
                        "syntax error, unexpected character in string offset, expecting \"-\" or identifier or variable or number",
                        at,
                    ));
                }
            };
            if self.peek() != Some(b']') {
                return Err(self.parse_error(
                    "syntax error, unexpected character in string offset, expecting \"]\"",
                    self.pos,
                ));
            }
            self.pos += 1;
            let span = Span::new(at, self.pos);
            for kind in [TokenKind::LBracket, kind, TokenKind::RBracket] {
                tokens.push(Token { kind, span });
            }
        }
        tokens.push(self.eof_here());
        Ok(tokens)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, delta: usize) -> Option<u8> {
        self.bytes.get(self.pos + delta).copied()
    }

    fn starts_with(&self, needle: &[u8]) -> bool {
        self.bytes[self.pos..].starts_with(needle)
    }

    fn parse_error(&self, message: impl Into<String>, offset: usize) -> Diagnostic {
        Diagnostic::parse_error(
            message,
            self.source.path().to_path_buf(),
            self.source.line_col(offset),
        )
    }
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn is_ident_continue(b: u8) -> bool {
    is_ident_start(b) || b.is_ascii_digit()
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
