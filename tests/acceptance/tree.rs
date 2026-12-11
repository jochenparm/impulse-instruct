//! The window's controls as `GET /api/ui/tree` lists them, and how a test
//! finds one by stable identifier, name or relative position.

use serde::Deserialize;

/// One node of the tree (`src/ui/probe.rs`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Node {
    pub id: Option<String>,
    pub role: String,
    pub label: Option<String>,
    pub value: Option<String>,
    /// `[left, top, right, bottom]` in points from the window's top left.
    pub bounds: Option<[f64; 4]>,
    pub toggled: Option<bool>,
    pub disabled: bool,
}

/// One frame's tree, nodes in reading order.
#[derive(Clone, Debug, Deserialize)]
pub struct Tree {
    pub frame: u64,
    pub focused: Option<usize>,
    pub pixels_per_point: f64,
    pub nodes: Vec<Node>,
}

impl Node {
    /// Its label, or its value when it has no label (a `ComboBox` shows only
    /// its current text).
    pub fn name(&self) -> Option<&str> {
        self.label
            .as_deref()
            .filter(|l| !l.is_empty())
            .or(self.value.as_deref())
    }

    pub fn center(&self) -> Option<(f64, f64)> {
        self.bounds
            .map(|[l, t, r, b]| ((l + r) / 2.0, (t + b) / 2.0))
    }
}

impl Tree {
    /// Every node `matches` accepts, in reading order.
    pub fn all(&self, matches: impl Fn(&Node) -> bool) -> Vec<&Node> {
        self.nodes.iter().filter(|n| matches(n)).collect()
    }

    /// Every node named `name`, in reading order.
    pub fn named(&self, name: &str) -> Vec<&Node> {
        self.all(|n| n.name() == Some(name))
    }

    /// An identifier must select one control, even when two labels are identical.
    pub fn by_id(&self, id: &str) -> Option<&Node> {
        let mut matches = self.nodes.iter().filter(|n| n.id.as_deref() == Some(id));
        let node = matches.next()?;
        assert!(matches.next().is_none(), "duplicate UI id {id:?}");
        Some(node)
    }

    /// The first node named `name` that has bounds.
    pub fn find(&self, name: &str) -> Option<&Node> {
        self.named(name).into_iter().find(|n| n.bounds.is_some())
    }

    /// The node named `name` closest to the node named `anchor`.
    pub fn near(&self, name: &str, anchor: &str) -> Option<&Node> {
        let (ax, ay) = self.find(anchor)?.center()?;
        let distance = |n: &Node| n.center().map(|(x, y)| (x - ax).hypot(y - ay));
        self.named(name)
            .into_iter()
            .filter_map(|n| Some((distance(n)?, n)))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, n)| n)
    }

    /// The nearest node to the right of the node named `anchor` on its row
    /// (a value beside its label); the smaller one when two start together.
    pub fn right_of(&self, anchor: &str) -> Option<&Node> {
        let [_, top, right, bottom] = self.find(anchor)?.bounds?;
        let row = (top + bottom) / 2.0;
        self.nodes
            .iter()
            .filter_map(|n| {
                let [l, t, r, b] = n.bounds?;
                (l >= right - 0.5 && t <= row && row <= b).then_some((
                    l - right,
                    (r - l) * (b - t),
                    n,
                ))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
            .map(|(_, _, n)| n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(role: &str, label: Option<&str>, value: Option<&str>, bounds: [f64; 4]) -> Node {
        Node {
            role: role.into(),
            label: label.map(Into::into),
            value: value.map(Into::into),
            bounds: Some(bounds),
            ..Node::default()
        }
    }

    fn tree() -> Tree {
        Tree {
            frame: 1,
            focused: None,
            pixels_per_point: 1.0,
            nodes: vec![
                node("Label", Some("Lead"), Some("Lead"), [0.0, 0.0, 40.0, 20.0]),
                node("Button", Some("Mute"), None, [50.0, 0.0, 70.0, 20.0]),
                node(
                    "Label",
                    Some("Bass"),
                    Some("Bass"),
                    [0.0, 100.0, 40.0, 120.0],
                ),
                node("Button", Some("Mute"), None, [50.0, 100.0, 70.0, 120.0]),
                node(
                    "Label",
                    Some("Length"),
                    Some("Length"),
                    [0.0, 200.0, 40.0, 220.0],
                ),
                node("GenericContainer", None, None, [44.0, 190.0, 300.0, 230.0]),
                node("SpinButton", None, Some("240"), [44.0, 200.0, 90.0, 220.0]),
                node(
                    "ComboBox",
                    Some(""),
                    Some("+ Effect"),
                    [0.0, 300.0, 90.0, 320.0],
                ),
            ],
        }
    }

    #[test]
    fn a_name_is_the_label_or_else_the_value() {
        let tree = tree();
        assert_eq!(tree.named("Mute").len(), 2);
        assert_eq!(
            tree.find("+ Effect").map(|n| n.role.as_str()),
            Some("ComboBox")
        );
        assert_eq!(tree.find("Nothing"), None);
    }

    #[test]
    #[should_panic(expected = "duplicate UI id")]
    fn duplicate_ids_are_ambiguous_even_with_different_labels() {
        let mut tree = tree();
        tree.nodes[0].id = Some("track.name".into());
        tree.nodes[1].id = Some("track.name".into());
        tree.by_id("track.name");
    }

    #[test]
    fn near_tells_identical_controls_apart_by_position() {
        let tree = tree();
        let mute = tree.near("Mute", "Bass").unwrap();
        assert_eq!(mute.bounds.unwrap()[1], 100.0);
    }

    #[test]
    fn right_of_finds_the_value_beside_its_label() {
        let tree = tree();
        let length = tree.right_of("Length").unwrap();
        assert_eq!(
            (length.role.as_str(), length.value.as_deref()),
            ("SpinButton", Some("240"))
        );
        assert_eq!(
            tree.right_of("Bass").and_then(|n| n.label.as_deref()),
            Some("Mute")
        );
    }
}
