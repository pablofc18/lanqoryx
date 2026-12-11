//! A tiny DOM over quick-xml: `UPnP` documents are small, and walking a tree
//! keeps the description and SOAP parsers obvious.

use anyhow::{Result, bail};
use quick_xml::Reader;
use quick_xml::events::Event;

#[derive(Debug, Default, Clone)]
pub struct Node {
    /// Local name, without namespace prefix.
    pub name: String,
    pub text: String,
    pub children: Vec<Node>,
}

impl Node {
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Text of the direct child `name`, trimmed.
    pub fn child_text(&self, name: &str) -> Option<&str> {
        self.child(name).map(|c| c.text.trim())
    }

    /// Every descendant (depth first) named `name`.
    pub fn descendants<'a>(&'a self, name: &'a str) -> Box<dyn Iterator<Item = &'a Node> + 'a> {
        Box::new(self.children.iter().flat_map(move |c| {
            let me = (c.name == name).then_some(c);
            me.into_iter().chain(c.descendants(name))
        }))
    }
}

pub fn parse(xml: &str) -> Result<Node> {
    let mut reader = Reader::from_str(xml);
    let mut stack = vec![Node::default()];
    loop {
        match reader.read_event()? {
            Event::Start(e) => stack.push(Node {
                name: e.local_name().as_ref().to_string(),
                ..Default::default()
            }),
            Event::Empty(e) => {
                let node = Node {
                    name: e.local_name().as_ref().to_string(),
                    ..Default::default()
                };
                top(&mut stack)?.children.push(node);
            }
            Event::End(_) => {
                let node = stack.pop().expect("stack never empty");
                top(&mut stack)?.children.push(node);
            }
            Event::Text(t) => top(&mut stack)?.text.push_str(&t.xml10_content()),
            Event::CData(t) => top(&mut stack)?.text.push_str(&t.xml10_content()),
            Event::GeneralRef(r) => {
                let ch = if r.is_char_ref() {
                    r.resolve_char_ref()?
                } else {
                    match &*r {
                        "amp" => Some('&'),
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "quot" => Some('"'),
                        "apos" => Some('\''),
                        _ => None,
                    }
                };
                if let Some(ch) = ch {
                    top(&mut stack)?.text.push(ch);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if stack.len() != 1 {
        bail!("unbalanced XML");
    }
    Ok(stack.pop().expect("root"))
}

fn top(stack: &mut [Node]) -> Result<&mut Node> {
    match stack.last_mut() {
        Some(n) => Ok(n),
        None => bail!("unbalanced XML"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_namespaces_entities_and_nesting() {
        let root = parse(
            r#"<?xml version="1.0"?>
            <s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/">
              <s:Body><u:R xmlns:u="urn:x"><Desc>Xbox &amp; co &#233;</Desc><Empty/></u:R></s:Body>
            </s:Envelope>"#,
        )
        .unwrap();
        let r = root.descendants("R").next().unwrap();
        assert_eq!(r.child_text("Desc"), Some("Xbox & co é"));
        assert!(r.child("Empty").is_some());
        assert_eq!(root.descendants("Desc").count(), 1);
    }

    #[test]
    fn rejects_unbalanced() {
        assert!(parse("<a><b></a>").is_err());
    }
}
