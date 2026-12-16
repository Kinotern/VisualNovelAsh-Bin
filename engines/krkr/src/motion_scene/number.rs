//! 有限算术表达式；只允许数字、括号和四则运算，不执行TJS。
pub(super) fn parse(text: &str) -> Option<f64> {
    if text.is_empty() {
        return Some(0.0);
    }
    if text.len() > 128 {
        return None;
    }
    struct Parser<'a> {
        b: &'a [u8],
        at: usize,
    }
    impl Parser<'_> {
        fn space(&mut self) {
            while self.b.get(self.at).is_some_and(u8::is_ascii_whitespace) {
                self.at += 1;
            }
        }
        fn expr(&mut self, depth: usize) -> Option<f64> {
            if depth > 16 {
                return None;
            }
            let mut n = self.term(depth)?;
            loop {
                self.space();
                let op = self.b.get(self.at).copied();
                if !matches!(op, Some(b'+' | b'-')) {
                    break;
                }
                self.at += 1;
                let b = self.term(depth)?;
                n = if op == Some(b'+') { n + b } else { n - b };
            }
            Some(n)
        }
        fn term(&mut self, depth: usize) -> Option<f64> {
            let mut n = self.value(depth)?;
            loop {
                self.space();
                let op = self.b.get(self.at).copied();
                if !matches!(op, Some(b'*' | b'/')) {
                    break;
                }
                self.at += 1;
                let b = self.value(depth)?;
                n = if op == Some(b'*') { n * b } else { n / b };
            }
            Some(n)
        }
        fn value(&mut self, depth: usize) -> Option<f64> {
            if depth > 16 {
                return None;
            }
            self.space();
            let sign = match self.b.get(self.at) {
                Some(b'-') => {
                    self.at += 1;
                    -1.0
                }
                Some(b'+') => {
                    self.at += 1;
                    1.0
                }
                _ => 1.0,
            };
            self.space();
            if self.b.get(self.at) == Some(&b'(') {
                self.at += 1;
                let n = self.expr(depth + 1)?;
                self.space();
                if self.b.get(self.at) != Some(&b')') {
                    return None;
                }
                self.at += 1;
                return Some(n * sign);
            }
            let start = self.at;
            while self.b.get(self.at).is_some_and(|c| c.is_ascii_digit() || *c == b'.') {
                self.at += 1;
            }
            Some(std::str::from_utf8(&self.b[start..self.at]).ok()?.parse::<f64>().ok()? * sign)
        }
    }
    let mut p = Parser { b: text.as_bytes(), at: 0 };
    let n = p.expr(0)?;
    p.space();
    (p.at == p.b.len() && n.is_finite()).then_some(n)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arithmetic_without_script_execution() {
        assert_eq!(parse("365-400"), Some(-35.0));
        assert_eq!(parse("-(2+3)*4/2"), Some(-10.0));
        for s in ["1/0", "sf.zoom", "System.exit()", "NaN", "1e1000", "1+", "((1)"] {
            assert!(parse(s).is_none(), "{s}");
        }
    }
}
