//! Finds VHDL, Verilog and SystemVerilog design units by name in source text.
//! A hierarchy is bound by module name alone: nothing in a file says where the
//! modules it instantiates are, or who instantiates its own. One pass over the
//! words of a source, outside comments and strings, tells both.
use super::{Hit, Look};
use rustc_hash::FxHashMap;
use std::path::Path;

pub(super) fn is_vhdl(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["vhd", "vhdl", "vho", "vht"].contains(&&*e.to_ascii_lowercase()))
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct Token<'a>(&'a [u8]);

impl Token<'_> {
    fn is_word(self) -> bool {
        self.0.first().is_some_and(|b| super::is_word(*b))
    }
}

/// Words and single punctuation characters. The text is lower case.
struct Tokens<'a> {
    text: &'a [u8],
    at: usize,
    vhdl: bool,
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        loop {
            let text = self.text;
            let start = self.at;
            let byte = *text.get(start)?;
            let next = text.get(start + 1).copied();
            self.at += 1;
            if byte.is_ascii_whitespace() {
                continue;
            }
            let line = if self.vhdl {
                byte == b'-' && next == Some(b'-')
            } else {
                byte == b'/' && next == Some(b'/')
            };
            if line {
                self.at = memchr::memchr(b'\n', &text[start..]).map_or(text.len(), |i| start + i);
                continue;
            }
            if byte == b'/' && next == Some(b'*') {
                self.at = memchr::memmem::find(&text[start + 2..], b"*/")
                    .map_or(text.len(), |i| start + i + 4);
                continue;
            }
            if byte == b'"' {
                while let Some(&b) = text.get(self.at) {
                    self.at += 1;
                    if b == b'\\' && !self.vhdl {
                        self.at += 1;
                    } else if b == b'"' || b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            if super::is_word(byte) {
                while text
                    .get(self.at)
                    .is_some_and(|b| super::is_word(*b) || *b == b'$')
                {
                    self.at += 1;
                }
            }
            return Some(Token(&text[start..self.at]));
        }
    }
}

/// Words that introduce the name of what they declare.
fn declares(word: &[u8], vhdl: bool) -> bool {
    if vhdl {
        matches!(word, b"entity" | b"package" | b"type" | b"subtype")
    } else {
        matches!(
            word,
            b"module"
                | b"macromodule"
                | b"interface"
                | b"package"
                | b"program"
                | b"class"
                | b"checker"
                | b"primitive"
        )
    }
}

/// Look for `words`, lower case, in lower case `text`. `found` receives the
/// index of each word that matched.
pub(super) fn scan(
    text: &[u8],
    vhdl: bool,
    look: Look,
    words: &FxHashMap<Vec<u8>, usize>,
    found: &mut Vec<usize>,
) -> Hit {
    let mut tokens = Tokens { text, at: 0, vhdl };
    // The last four tokens, the nearest first.
    let mut past = [Token::default(); 4];
    let mut typedef = false;
    let mut subprogram = false;
    let mut braces = 0usize;
    while let Some(token) = tokens.next() {
        match token.0 {
            b"typedef" => {
                typedef = true;
                braces = 0;
            }
            b"function" | b"task" | b"procedure" => subprogram = true,
            b"{" => braces += 1,
            b"}" => braces = braces.saturating_sub(1),
            b";" => {
                subprogram = false;
                typedef &= braces > 0;
            }
            b"(" => subprogram = false,
            _ => {}
        }
        if token.is_word()
            && let Some(&index) = words.get(token.0)
            && !found.contains(&index)
        {
            let mut ahead = Tokens {
                text,
                at: tokens.at,
                vhdl,
            };
            let hit = match look {
                Look::Definitions => {
                    let name = if matches!(past[0].0, b"automatic" | b"static" | b"body") {
                        &past[1..]
                    } else {
                        &past[..]
                    };
                    let next = ahead.next().unwrap_or_default();
                    declares(name[0].0, vhdl) && name[1].0 != b"virtual"
                        || past[0].0 == b"define" && past[1].0 == b"`"
                        || vhdl && past[0].0 == b"of" && past[2].0 == b"architecture"
                        || typedef && braces == 0 && next.0 == b";"
                        || subprogram && matches!(next.0, b"(" | b";" | b"return" | b"is")
                }
                Look::Instances if vhdl => {
                    past[0].0 == b"." && past[2].0 == b"entity"
                        || past[0].0 == b"component" && past[1].0 == b":"
                        || past[0].0 == b":"
                            && matches!(ahead.next().unwrap_or_default().0, b"port" | b"generic")
                }
                Look::Instances => !declares(past[0].0, false) && instance_follows(&mut ahead),
                _ => true,
            };
            if hit {
                found.push(index);
                // One file can match many names: who asks for definitions
                // stops once every name is found.
                if look != Look::Definitions || found.len() == words.len() {
                    return Hit::Strong;
                }
            }
        }
        past.rotate_right(1);
        past[0] = token;
    }
    if found.is_empty() {
        Hit::None
    } else {
        Hit::Strong
    }
}

/// `#(...) name (`, `#5 name (`, `name (` or `name [3:0] (` after a type.
fn instance_follows(ahead: &mut Tokens) -> bool {
    let Some(first) = ahead.next() else {
        return false;
    };
    if first.0 == b"#" {
        return true;
    }
    if !first.is_word() || first.0[0].is_ascii_digit() {
        return false;
    }
    let mut depth = 0usize;
    for token in ahead.take(64) {
        match token.0 {
            b"[" => depth += 1,
            b"]" => depth = depth.saturating_sub(1),
            b"(" if depth == 0 => return true,
            _ if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(text: &str, vhdl: bool, look: Look, word: &str) -> bool {
        let words = FxHashMap::from_iter([(word.as_bytes().to_vec(), 0)]);
        let text = text.to_ascii_lowercase();
        scan(text.as_bytes(), vhdl, look, &words, &mut Vec::new()) == Hit::Strong
    }

    #[test]
    fn definitions_and_instances_are_told_apart() {
        let sv = r#"
            // module fake (input a);
            `define DEPTH 4
            package bus_pkg;
              typedef struct packed { logic valid; logic [3:0] id; } req_t;
              typedef enum logic { IDLE, RUN } state_e;
              function automatic logic [3:0] next_id(input logic a); endfunction
            endpackage : bus_pkg
            module automatic top import bus_pkg::*; #(parameter W = 1) (input clk);
              fifo #(.W(W)) u_fifo (.clk);
              arb u_arb [1:0] (.clk);
              virtual interface axi_if vif;
              initial $display("ghost u_ghost (");
              logic counter;
              req_t req;
            endmodule
        "#;
        for name in [
            "bus_pkg", "req_t", "state_e", "next_id", "top", "depth", "fake", "fifo", "arb",
            "axi_if", "ghost", "counter", "valid",
        ] {
            let defined = ["bus_pkg", "req_t", "state_e", "next_id", "top", "depth"];
            assert_eq!(
                matches(sv, false, Look::Definitions, name),
                defined.contains(&name),
                "definition of {name}"
            );
            assert_eq!(
                matches(sv, false, Look::Instances, name),
                ["fifo", "arb"].contains(&name),
                "instance of {name}"
            );
        }
        assert!(matches(sv, false, Look::Uses, "counter"));
        assert!(!matches(sv, false, Look::Uses, "fake"));
    }

    #[test]
    fn vhdl_units_match_in_any_letter_case() {
        let vhdl = "
            -- entity ghost is
            ENTITY Uart IS END;
            architecture rtl of uart is
              component baud is port (clk : in std_logic); end component;
            begin
              u0 : entity work.Tx port map (clk => clk);
              u1 : baud port map (clk => clk);
              u2 : component Rx port map (clk => clk);
            end;
            architecture sim of split is begin end;
            package body util is end;
        ";
        for (name, defined, used) in [
            ("uart", true, false),
            ("split", true, false),
            ("util", true, false),
            ("tx", false, true),
            ("baud", false, true),
            ("rx", false, true),
            ("ghost", false, false),
        ] {
            assert_eq!(
                matches(vhdl, true, Look::Definitions, name),
                defined,
                "{name}"
            );
            assert_eq!(matches(vhdl, true, Look::Instances, name), used, "{name}");
        }
    }
}
