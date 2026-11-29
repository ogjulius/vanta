//! Minimal parser for Valve's text KeyValues (VDF) format, as used by
//! `libraryfolders.vdf`, `appmanifest_*.acf` and `localconfig.vdf`.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum Vdf {
    Str(String),
    Map(BTreeMap<String, Vdf>),
}

impl Vdf {
    /// Case-insensitive child lookup (Valve files are inconsistent with casing).
    pub fn get(&self, key: &str) -> Option<&Vdf> {
        match self {
            Vdf::Map(m) => m.get(key).or_else(|| {
                m.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(key))
                    .map(|(_, v)| v)
            }),
            Vdf::Str(_) => None,
        }
    }

    pub fn path(&self, keys: &[&str]) -> Option<&Vdf> {
        keys.iter().try_fold(self, |node, k| node.get(k))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Vdf::Str(s) => Some(s),
            Vdf::Map(_) => None,
        }
    }

    pub fn str_at(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Vdf::as_str)
    }

    pub fn as_map(&self) -> Option<&BTreeMap<String, Vdf>> {
        match self {
            Vdf::Map(m) => Some(m),
            Vdf::Str(_) => None,
        }
    }
}

struct Lexer<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

#[derive(Debug, PartialEq)]
enum Tok {
    Str(String),
    Open,
    Close,
}

impl<'a> Lexer<'a> {
    fn next_tok(&mut self) -> Result<Option<Tok>, String> {
        loop {
            match self.chars.peek().copied() {
                None => return Ok(None),
                Some(c) if c.is_whitespace() => {
                    self.chars.next();
                }
                Some('/') => {
                    self.chars.next();
                    if self.chars.peek() == Some(&'/') {
                        for c in self.chars.by_ref() {
                            if c == '\n' {
                                break;
                            }
                        }
                    } else {
                        return Err("unexpected '/'".into());
                    }
                }
                Some('{') => {
                    self.chars.next();
                    return Ok(Some(Tok::Open));
                }
                Some('}') => {
                    self.chars.next();
                    return Ok(Some(Tok::Close));
                }
                Some('"') => {
                    self.chars.next();
                    let mut s = String::new();
                    loop {
                        match self.chars.next() {
                            None => return Err("unterminated string".into()),
                            Some('"') => break,
                            Some('\\') => match self.chars.next() {
                                Some('n') => s.push('\n'),
                                Some('t') => s.push('\t'),
                                Some('\\') => s.push('\\'),
                                Some('"') => s.push('"'),
                                Some(o) => {
                                    s.push('\\');
                                    s.push(o);
                                }
                                None => return Err("unterminated escape".into()),
                            },
                            Some(c) => s.push(c),
                        }
                    }
                    return Ok(Some(Tok::Str(s)));
                }
                Some(_) => {
                    // Unquoted token (rare, but allowed by the format).
                    let mut s = String::new();
                    while let Some(&c) = self.chars.peek() {
                        if c.is_whitespace() || c == '{' || c == '}' || c == '"' {
                            break;
                        }
                        s.push(c);
                        self.chars.next();
                    }
                    return Ok(Some(Tok::Str(s)));
                }
            }
        }
    }
}

fn parse_map(lx: &mut Lexer, nested: bool) -> Result<BTreeMap<String, Vdf>, String> {
    let mut map = BTreeMap::new();
    loop {
        let key = match lx.next_tok()? {
            None if !nested => return Ok(map),
            None => return Err("unexpected end of input".into()),
            Some(Tok::Close) if nested => return Ok(map),
            Some(Tok::Close) => return Err("unexpected '}'".into()),
            Some(Tok::Open) => return Err("unexpected '{'".into()),
            Some(Tok::Str(k)) => k,
        };
        match lx.next_tok()? {
            Some(Tok::Str(v)) => {
                map.insert(key, Vdf::Str(v));
            }
            Some(Tok::Open) => {
                let child = parse_map(lx, true)?;
                map.insert(key, Vdf::Map(child));
            }
            _ => return Err(format!("missing value for key '{key}'")),
        }
    }
}

/// Parse a VDF document. The result is always a map of the top-level keys.
pub fn parse(input: &str) -> Result<Vdf, String> {
    let mut lx = Lexer {
        chars: input.chars().peekable(),
    };
    parse_map(&mut lx, false).map(Vdf::Map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_appmanifest() {
        let src = r#"
"AppState"
{
	"appid"		"730"
	"name"		"Counter-Strike 2"
	"StateFlags"		"4"
	"installdir"		"Counter-Strike Global Offensive"
	"UserConfig"
	{
		"language"		"english"
	}
}"#;
        let v = parse(src).unwrap();
        let app = v.get("AppState").unwrap();
        assert_eq!(app.str_at("appid"), Some("730"));
        assert_eq!(app.str_at("NAME"), Some("Counter-Strike 2"));
        assert_eq!(
            app.path(&["userconfig", "language"]).and_then(Vdf::as_str),
            Some("english")
        );
    }

    #[test]
    fn handles_escapes_and_comments() {
        let v =
            parse("// comment\n\"a\" \"C:\\\\Games\\\\x\"\n\"b\" { \"c\" \"q\\\"q\" }").unwrap();
        assert_eq!(v.str_at("a"), Some("C:\\Games\\x"));
        assert_eq!(v.path(&["b", "c"]).and_then(Vdf::as_str), Some("q\"q"));
    }

    #[test]
    fn rejects_malformed() {
        assert!(parse("\"a\" {").is_err());
        assert!(parse("\"a\"").is_err());
        assert!(parse("}").is_err());
    }

    fn map_of(src: &str) -> BTreeMap<String, Vdf> {
        parse(src).unwrap().as_map().unwrap().clone()
    }

    #[test]
    fn empty_and_whitespace_only_input_is_an_empty_document() {
        // Steam writes zero-length files while a client is shutting down; that
        // is not a parse failure, it is an empty document.
        assert!(map_of("").is_empty());
        assert!(map_of("   \t\r\n  ").is_empty());
        assert!(map_of("// nothing but a comment").is_empty());
        assert!(
            map_of("// a comment with no trailing newline").is_empty(),
            "a comment may run to end of file"
        );
    }

    #[test]
    fn empty_block_is_a_map_not_a_string() {
        let v = parse("\"apps\" { }").unwrap();
        let apps = v.get("apps").unwrap();
        assert!(apps.as_map().unwrap().is_empty());
        assert_eq!(apps.as_str(), None, "an empty block is never a string");
    }

    #[test]
    fn deep_nesting_is_followed() {
        let v =
            parse("\"a\" { \"b\" { \"c\" { \"d\" { \"e\" { \"leaf\" \"found\" } } } } }").unwrap();
        assert_eq!(
            v.path(&["a", "b", "c", "d", "e", "leaf"])
                .and_then(Vdf::as_str),
            Some("found")
        );
        assert_eq!(v.path(&["a", "b", "c", "nope"]), None);
        assert_eq!(
            v.path(&["a", "b", "c", "d", "e", "leaf", "deeper"]),
            None,
            "descending into a string yields nothing instead of panicking"
        );
    }

    #[test]
    fn path_with_no_keys_returns_the_document() {
        let v = parse("\"a\" \"1\"").unwrap();
        assert_eq!(v.path(&[]), Some(&v));
    }

    #[test]
    fn accessors_are_type_safe() {
        let v = parse("\"s\" \"x\" \"m\" { \"k\" \"v\" }").unwrap();
        let s = v.get("s").unwrap();
        let m = v.get("m").unwrap();
        assert_eq!(s.as_str(), Some("x"));
        assert_eq!(s.as_map(), None);
        assert_eq!(s.get("anything"), None);
        assert_eq!(s.str_at("anything"), None);
        assert_eq!(m.as_str(), None);
        assert_eq!(m.str_at("k"), Some("v"));
        assert_eq!(
            m.str_at("m"),
            None,
            "str_at on a nested block is None, not a stringified map"
        );
    }

    #[test]
    fn exact_key_match_wins_over_case_insensitive_fallback() {
        let v = parse("\"Name\" \"cased\" \"name\" \"exact\"").unwrap();
        assert_eq!(v.str_at("name"), Some("exact"));
        assert_eq!(v.str_at("Name"), Some("cased"));
        // Only when there is no exact match does casing get ignored.
        assert_eq!(v.str_at("NAME"), Some("cased"), "BTreeMap order picks Name");
    }

    #[test]
    fn duplicate_keys_keep_the_last_value() {
        // Valve's own files occasionally repeat a key; the parser is a map, so
        // the final occurrence wins. Pinned because silently dropping the first
        // value is a behaviour callers depend on.
        assert_eq!(map_of("\"k\" \"first\" \"k\" \"second\"").len(), 1);
        assert_eq!(
            parse("\"k\" \"first\" \"k\" \"second\"")
                .unwrap()
                .str_at("k"),
            Some("second")
        );
        // A block replacing a string (and vice versa) also just overwrites.
        assert!(parse("\"k\" \"s\" \"k\" { \"a\" \"b\" }")
            .unwrap()
            .get("k")
            .unwrap()
            .as_map()
            .is_some());
    }

    #[test]
    fn unquoted_tokens_are_accepted() {
        // The format permits bare tokens; Steam uses them in a few config files.
        let v = parse("key value").unwrap();
        assert_eq!(v.str_at("key"), Some("value"));
        let v = parse("appid 730\nname CS2").unwrap();
        assert_eq!(v.str_at("appid"), Some("730"));
        assert_eq!(v.str_at("name"), Some("CS2"));
        // A brace terminates a bare token without whitespace.
        let v = parse("outer{inner value}").unwrap();
        assert_eq!(
            v.path(&["outer", "inner"]).and_then(Vdf::as_str),
            Some("value")
        );
        // A slash inside a bare token is fine.
        assert_eq!(parse("k a/b/c").unwrap().str_at("k"), Some("a/b/c"));
    }

    #[test]
    fn bare_token_starting_with_a_slash_is_rejected() {
        // KNOWN LIMITATION: the lexer treats a leading '/' as the start of a
        // comment, so legacy unquoted absolute paths cannot be parsed. Steam
        // always quotes paths, so this has no practical effect today, but it is
        // pinned so a future lexer change is a deliberate one.
        let err = parse("\"1\" /mnt/games/SteamLibrary").unwrap_err();
        assert!(err.contains("unexpected '/'"), "{err}");
        // Quoted paths, which is what Steam actually writes, work fine.
        assert_eq!(
            parse("\"1\" \"/mnt/games/SteamLibrary\"")
                .unwrap()
                .str_at("1"),
            Some("/mnt/games/SteamLibrary")
        );
    }

    #[test]
    fn escape_sequences() {
        let v =
            parse("\"nl\" \"a\\nb\" \"tab\" \"a\\tb\" \"bs\" \"a\\\\b\" \"q\" \"a\\\"b\"").unwrap();
        assert_eq!(v.str_at("nl"), Some("a\nb"));
        assert_eq!(v.str_at("tab"), Some("a\tb"));
        assert_eq!(v.str_at("bs"), Some("a\\b"));
        assert_eq!(v.str_at("q"), Some("a\"b"));
        // An unrecognised escape keeps both characters rather than guessing.
        assert_eq!(parse("\"k\" \"a\\qb\"").unwrap().str_at("k"), Some("a\\qb"));
    }

    #[test]
    fn braces_and_slashes_inside_quotes_are_literal_text() {
        let v =
            parse("\"k\" \"{not a block}\" \"c\" \"http://example.com // not a comment\"").unwrap();
        assert_eq!(v.str_at("k"), Some("{not a block}"));
        assert_eq!(
            v.str_at("c"),
            Some("http://example.com // not a comment"),
            "comments are not recognised inside a quoted string"
        );
    }

    #[test]
    fn comments_may_appear_between_any_tokens() {
        let v = parse(
            "// leading\n\
             \"AppState\" // after a key\n\
             { // after a brace\n\
             \t\"appid\" \"730\" // after a pair\n\
             } // trailing\n",
        )
        .unwrap();
        assert_eq!(
            v.path(&["AppState", "appid"]).and_then(Vdf::as_str),
            Some("730")
        );
    }

    #[test]
    fn crlf_line_endings_are_handled() {
        let v = parse("\"AppState\"\r\n{\r\n\t\"appid\"\t\t\"730\"\r\n}\r\n").unwrap();
        assert_eq!(
            v.path(&["AppState", "appid"]).and_then(Vdf::as_str),
            Some("730")
        );
    }

    #[test]
    fn non_ascii_values_survive_unchanged() {
        let v = parse("\"name\" \"Pokémon — 大乱闘 🎮\"").unwrap();
        assert_eq!(v.str_at("name"), Some("Pokémon — 大乱闘 🎮"));
    }

    #[test]
    fn malformed_input_is_always_an_error_never_a_panic_or_partial_parse() {
        // Each of these is a shape a half-written or corrupted Valve file takes.
        let cases: &[(&str, &str)] = &[
            ("\"unterminated string", "unterminated string"),
            ("\"k\" \"trailing escape\\", "unterminated escape"),
            ("{", "unexpected '{'"),
            ("}", "unexpected '}'"),
            ("\"k\" { \"orphan\" }", "missing value for key 'orphan'"),
            ("\"k\" }", "missing value for key 'k'"),
            ("\"k\" { \"a\" \"b\"", "unexpected end of input"),
            ("\"k\"", "missing value for key 'k'"),
            ("/not-a-comment", "unexpected '/'"),
        ];
        for (src, expected) in cases {
            let err = parse(src).unwrap_err();
            assert!(
                err.contains(expected),
                "parsing {src:?} gave {err:?}, expected it to mention {expected:?}"
            );
        }
    }

    #[test]
    fn unbalanced_closing_brace_after_a_complete_block_is_rejected() {
        assert!(parse("\"a\" { \"b\" \"c\" } }").is_err());
    }
}
