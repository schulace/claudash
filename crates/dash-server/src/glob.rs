//! Tiny glob matcher: `*` matches any run of characters, `?` one character.
//! Used for source/run globs in filters, alert rules and token scopes.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Glob(String);

impl Glob {
    pub fn new(s: impl Into<String>) -> Self {
        Self(s.into())
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// No wildcards: the glob only matches itself.
    pub fn is_literal(&self) -> bool {
        !self.0.contains(['*', '?'])
    }
    pub fn matches(&self, s: &str) -> bool {
        let p: Vec<char> = self.0.chars().collect();
        let t: Vec<char> = s.chars().collect();
        // Iterative wildcard match with backtracking to the last `*`.
        let (mut pi, mut ti) = (0, 0);
        let mut star: Option<(usize, usize)> = None;
        while ti < t.len() {
            if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
                pi += 1;
                ti += 1;
            } else if pi < p.len() && p[pi] == '*' {
                star = Some((pi, ti));
                pi += 1;
            } else if let Some((sp, st)) = star {
                pi = sp + 1;
                ti = st + 1;
                star = Some((sp, st + 1));
            } else {
                return false;
            }
        }
        while pi < p.len() && p[pi] == '*' {
            pi += 1;
        }
        pi == p.len()
    }
}

impl<'de> serde::Deserialize<'de> for Glob {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Glob)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(Glob::new("train-*").matches("train-seg"));
        assert!(!Glob::new("train-*").matches("xtrain-seg"));
        assert!(Glob::new("*").matches(""));
        assert!(Glob::new("a?c").matches("abc"));
        assert!(!Glob::new("a?c").matches("ac"));
        assert!(Glob::new("loss*").matches("loss.train"));
        assert!(Glob::new("*a*b").matches("xxaxxb"));
        assert!(!Glob::new("*a*b").matches("xxaxxbc"));
        assert!(Glob::new("claude-code").is_literal());
    }
}
