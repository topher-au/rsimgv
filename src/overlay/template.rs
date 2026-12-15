//! Text templates for overlay elements, with substitution in the style of mpv's `${property}`:
//!
//! - `${name}` is the value of the property `name`, or nothing while it has none.
//! - `${name:text}` is the value, or `text` while the property has none. The text is itself a template.
//! - `${?name:text}` is `text` only while the property has a value.
//! - `${!name:text}` is `text` only while the property has no value.
//! - `${?name==value:text}` is `text` only while the property's value is `value`.
//! - `${?name!=value:text}` is `text` only while the property's value is not `value`. Numeric values compare as
//!   numbers, so `0` and `0.0` are equal.
//! - `$$` is a dollar sign, and `\` before any character in a `text` or comparison value makes it literal, such as
//!   `\}`.
//!
//! A property with an empty value counts as having none. A `${` that is never closed is plain text. Properties
//! nested deeper than `MAX_DEPTH` are refused: the whole template then parses as an empty one, rather than being
//! built (and later rendered and dropped) by recursing without bound.

/// A parsed template.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Template(Vec<Node>);

#[derive(Debug, Clone, PartialEq)]
enum Node {
    Text(String),
    /// `${name}` or `${name:fallback}`.
    Value { name: String, fallback: Template },
    /// `${?name:body}`, `${!name:body}`, or with a comparison such as `${?name!=value:body}`.
    Condition { name: String, negate: bool, comparison: Option<(bool, String)>, body: Template },
}

/// How deeply properties may nest (`${a:${a:…}}`). Templates in layouts nest a few deep; past this the template
/// is rejected. The same bound keeps rendering and dropping a template from recursing without bound.
const MAX_DEPTH: usize = 32;

struct Parser {
    chars: Vec<char>,
    at: usize,
    /// Set when the depth cap is hit, so the rest of the parse unwinds at once (instead of the offending `${`
    /// being re-read as text and the text after it re-parsed at nearly the same depth, over and over).
    too_deep: bool,
}

impl Parser {
    /// The nodes up to the end of the text, or up to the `}` that closes a `${` when `nested`. The `}` is consumed.
    /// `None` if a nested template reaches the end of the text without being closed, or past the depth cap.
    fn nodes(&mut self, nested: bool, depth: usize) -> Option<Vec<Node>> {
        let mut nodes = Vec::new();
        let mut text = String::new();
        while let Some(&c) = self.chars.get(self.at) {
            match c {
                '}' if nested => {
                    self.at += 1;
                    flush(&mut nodes, &mut text);
                    return Some(nodes);
                }
                '\\' if nested && self.at + 1 < self.chars.len() => {
                    text.push(self.chars[self.at + 1]);
                    self.at += 2;
                }
                '$' if self.chars.get(self.at + 1) == Some(&'$') => {
                    text.push('$');
                    self.at += 2;
                }
                '$' if self.chars.get(self.at + 1) == Some(&'{') => {
                    let start = self.at;
                    self.at += 2;
                    match self.property(depth) {
                        Some(node) => {
                            flush(&mut nodes, &mut text);
                            nodes.push(node);
                        }
                        None if self.too_deep => return None,
                        None => {
                            // Not closed, so the `${` is text and what follows is read again as the text it is.
                            self.at = start + 2;
                            text.push_str("${");
                        }
                    }
                }
                _ => {
                    text.push(c);
                    self.at += 1;
                }
            }
        }
        if nested {
            return None;
        }
        flush(&mut nodes, &mut text);
        Some(nodes)
    }

    /// The property after a `${`, up to its closing `}`, at nesting `depth`. Past `MAX_DEPTH` the property is
    /// refused (`too_deep` is set and `None` returned) instead of recursing into its body.
    fn property(&mut self, depth: usize) -> Option<Node> {
        if depth >= MAX_DEPTH {
            self.too_deep = true;
            return None;
        }
        let negate_or_condition = match self.chars.get(self.at) {
            Some('?') => Some(false),
            Some('!') => Some(true),
            _ => None,
        };
        if negate_or_condition.is_some() {
            self.at += 1;
        }
        let mut name = String::new();
        let mut comparison = None;
        loop {
            match *self.chars.get(self.at)? {
                '}' => {
                    self.at += 1;
                    let name = name.trim().to_owned();
                    return Some(match negate_or_condition {
                        Some(negate) => Node::Condition { name, negate, comparison, body: Template::default() },
                        None => Node::Value { name, fallback: Template::default() },
                    });
                }
                ':' => {
                    self.at += 1;
                    let body = Template(self.nodes(true, depth + 1)?);
                    let name = name.trim().to_owned();
                    return Some(match negate_or_condition {
                        Some(negate) => Node::Condition { name, negate, comparison, body },
                        None => Node::Value { name, fallback: body },
                    });
                }
                '=' if negate_or_condition == Some(false) && self.chars.get(self.at + 1) == Some(&'=') => {
                    self.at += 2;
                    comparison = Some((true, self.comparison_value()?));
                }
                '!' if negate_or_condition == Some(false) && self.chars.get(self.at + 1) == Some(&'=') => {
                    self.at += 2;
                    comparison = Some((false, self.comparison_value()?));
                }
                c => {
                    name.push(c);
                    self.at += 1;
                }
            }
        }
    }

    /// The value a comparison looks for, after `==` or `!=`, up to the `:` that starts the body or the `}` that closes
    /// the condition. Backslashes escape the character after them.
    fn comparison_value(&mut self) -> Option<String> {
        let mut value = String::new();
        while let Some(&c) = self.chars.get(self.at) {
            match c {
                ':' | '}' => return Some(value.trim().to_owned()),
                '\\' if self.at + 1 < self.chars.len() => {
                    value.push(self.chars[self.at + 1]);
                    self.at += 2;
                }
                _ => {
                    value.push(c);
                    self.at += 1;
                }
            }
        }
        None
    }
}

fn flush(nodes: &mut Vec<Node>, text: &mut String) {
    if !text.is_empty() {
        nodes.push(Node::Text(std::mem::take(text)));
    }
}

impl Template {
    pub fn parse(source: &str) -> Self {
        let mut parser = Parser { chars: source.chars().collect(), at: 0, too_deep: false };
        let nodes = parser.nodes(false, 0);
        // Past the depth cap the template is rejected whole, as an empty one.
        if parser.too_deep {
            Self::default()
        } else {
            Self(nodes.unwrap_or_default())
        }
    }

    /// The text the template makes, with each property's value from `lookup`.
    pub fn render(&self, lookup: &dyn Fn(&str) -> Option<String>) -> String {
        let mut out = String::new();
        self.render_into(&mut out, lookup, 0);
        out
    }

    fn render_into(&self, out: &mut String, lookup: &dyn Fn(&str) -> Option<String>, depth: usize) {
        // Parsed templates are already within the cap; this keeps rendering bounded however a template was made.
        if depth > MAX_DEPTH {
            return;
        }
        let value = |name: &str| lookup(name).filter(|value| !value.is_empty());
        for node in &self.0 {
            match node {
                Node::Text(text) => out.push_str(text),
                Node::Value { name, fallback } => match value(name) {
                    Some(value) => out.push_str(&value),
                    None => fallback.render_into(out, lookup, depth + 1),
                },
                Node::Condition { name, negate, comparison, body } => {
                    let actual = value(name);
                    let show = match comparison {
                        Some((equal, expected)) => actual.is_some_and(|actual| same_value(&actual, expected) == *equal),
                        None => actual.is_some() != *negate,
                    };
                    if show {
                        body.render_into(out, lookup, depth + 1);
                    }
                }
            }
        }
    }
}

/// Whether two property values are the same. Values that both read as numbers are compared as numbers, so `0` and
/// `0.0` are equal.
fn same_value(actual: &str, expected: &str) -> bool {
    let actual = actual.trim();
    if actual == expected.trim() {
        return true;
    }
    match (actual.parse::<f64>(), expected.trim().parse::<f64>()) {
        (Ok(a), Ok(b)) => (a - b).abs() < f64::EPSILON,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(source: &str) -> String {
        Template::parse(source).render(&|name| match name {
            "time" => Some("1:23".to_owned()),
            "speed" => Some("1.5".to_owned()),
            "views" => Some("0".to_owned()),
            "empty" => Some(String::new()),
            _ => None,
        })
    }

    #[test]
    fn properties_are_replaced_by_their_values() {
        assert_eq!(render("${time} at ${speed}x"), "1:23 at 1.5x");
        assert_eq!(render("[${missing}]"), "[]");
    }

    #[test]
    fn a_fallback_stands_in_for_a_missing_or_empty_value() {
        assert_eq!(render("${missing:--:--}"), "--:--");
        assert_eq!(render("${empty:none}"), "none");
        assert_eq!(render("${time:never}"), "1:23");
        assert_eq!(render("${missing:${speed}}"), "1.5");
    }

    #[test]
    fn conditions_show_text_by_whether_a_value_is_there() {
        assert_eq!(render("${?speed:${speed}x}"), "1.5x");
        assert_eq!(render("${?missing:hidden}"), "");
        assert_eq!(render("${?empty:hidden}"), "");
        assert_eq!(render("${!missing:no value}"), "no value");
        assert_eq!(render("${!time:no value}"), "");
    }

    #[test]
    fn comparisons_show_text_by_the_value_itself() {
        assert_eq!(render("${?speed==1.5:fast}"), "fast");
        assert_eq!(render("${?speed!=1.5:hidden}"), "");
        assert_eq!(render("${?speed!=0:${speed}x}"), "1.5x");
        assert_eq!(render("${?views==0:no views}"), "no views");
        assert_eq!(render("${?views!=0:${views} views}"), "");
        assert_eq!(render("${?views==0.0:same number}"), "same number");
        assert_eq!(render("${?missing==0:hidden}"), "");
        assert_eq!(render("${?missing!=0:hidden}"), "");
        assert_eq!(render("${?speed==1.50:same number}"), "same number");
    }

    #[test]
    fn dollars_and_backslashes_escape() {
        assert_eq!(render("$$${time}"), "$1:23");
        assert_eq!(render("${missing:a\\}b}"), "a}b");
        assert_eq!(render("100%"), "100%");
    }

    #[test]
    fn deeply_nested_templates_are_rejected_rather_than_recursed_into() {
        let nested = |depth: usize| format!("{}{}{}", "${a:".repeat(depth), "x", "}".repeat(depth));
        assert_eq!(Template::parse(&nested(10)).render(&|_| None), "x", "nesting within the cap still works");
        assert_eq!(Template::parse(&nested(MAX_DEPTH)).render(&|_| None), "x", "and so does nesting up to the cap");
        // Far past the cap the template is rejected whole (it renders as empty), promptly and without overflowing
        // the stack in parsing, rendering or dropping — this test completing at all is half the assertion.
        let deep = Template::parse(&nested(100));
        assert_eq!(deep.render(&|_| None), "");
        drop(deep);
        drop(Template::parse(&nested(MAX_DEPTH)));
    }

    #[test]
    fn an_unclosed_property_is_text() {
        assert_eq!(render("${time"), "${time");
        assert_eq!(render("${?missing:text ${time}"), "${?missing:text 1:23");
    }
}
