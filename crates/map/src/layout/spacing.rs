//! A scale bar's and a legend's own measures, as other programs' layouts give them.

use super::*;

/// The most any measure here takes, in points: past any page's part.
const MOST: f64 = 2000.0;

/// How a scale bar with sizes of its own is drawn: from the foot of its box up (or, with its
/// numbers below, its line over its marks), each size in points of 1/72 inch whatever the box.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScaleMarks {
    /// How tall the marks at the divisions and at the subdivisions are; 0 for none.
    pub division: f64,
    pub subdivision: f64,
    /// The width of the lines.
    pub width: f64,
    /// How tall an alternating bar is.
    pub bar: f64,
    /// Whether that bar has two rows, each dark where the other is light.
    pub double: bool,
    /// The room between the marks and the numbers, and before the unit.
    pub gap: f64,
    pub unit_gap: f64,
    /// Whether the middle of the first division has a number too.
    pub midpoint: bool,
}

impl Default for ScaleMarks {
    fn default() -> Self {
        ScaleMarks { division: 7.0, subdivision: 5.0, width: 1.0, bar: 10.0, double: false, gap: 3.0, unit_gap: 3.0, midpoint: false }
    }
}

impl ScaleMarks {
    pub(super) fn clamp(&mut self) {
        let ScaleMarks { division, subdivision, width, bar, gap, unit_gap, .. } = self;
        clamp_all([division, subdivision, width, bar, gap, unit_gap]);
    }
}

/// The room between a legend's parts, in points of 1/72 inch where its text is `text_size` points:
/// a legend given another text size keeps their proportions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LegendSpacing {
    /// The text size the others are measured beside.
    pub text_size: f64,
    /// Under the title, under a layer's name, between classes and between layers.
    pub title: f64,
    pub name: f64,
    pub class: f64,
    pub item: f64,
    /// Between a patch and its label, and between two columns.
    pub patch: f64,
    pub column: f64,
    /// The smallest its text is drawn to fit its box.
    pub min_text: f64,
    /// The layers listed without their names over their classes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unnamed: Vec<String>,
    /// The text over a layer's classes, under its name, by the layer's name; how large it is, and
    /// the room under it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub over: Vec<(String, String)>,
    pub over_text: f64,
    pub over_gap: f64,
    /// The text over a layer and those after it, such as their group's name, above its own name, by
    /// the layer's name; sized and spaced as `over`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<(String, String)>,
    /// The layers in one symbol shown by their patch alone.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bare: Vec<String>,
}

impl Default for LegendSpacing {
    fn default() -> Self {
        LegendSpacing {
            text_size: 10.0,
            title: 5.0,
            name: 5.0,
            class: 5.0,
            item: 5.0,
            patch: 5.0,
            column: 5.0,
            min_text: 4.0,
            unnamed: Vec::new(),
            over: Vec::new(),
            over_text: 10.0,
            over_gap: 5.0,
            groups: Vec::new(),
            bare: Vec::new(),
        }
    }
}

impl LegendSpacing {
    pub(super) fn clamp(&mut self) {
        let LegendSpacing {
            text_size,
            title,
            name,
            class,
            item,
            patch,
            column,
            min_text,
            unnamed,
            over,
            over_text,
            over_gap,
            groups,
            bare,
        } = self;
        clamp_all([title, name, class, item, patch, column, min_text, over_text, over_gap]);
        *text_size = if text_size.is_finite() { text_size.clamp(1.0, MOST) } else { 10.0 };
        unnamed.truncate(10_000);
        over.truncate(10_000);
        groups.truncate(10_000);
        bare.truncate(10_000);
    }

    /// The text over the classes of the layer `name`.
    pub fn text_over(&self, name: &str) -> Option<&str> {
        self.over.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, t)| t.as_str())
    }

    /// The text over the layer `name` and those after it.
    pub fn group_over(&self, name: &str) -> Option<&str> {
        self.groups.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, t)| t.as_str())
    }

    /// Whether the layer `name`, in one symbol, is shown by its patch alone.
    pub fn is_bare(&self, name: &str) -> bool {
        self.bare.iter().any(|n| n.eq_ignore_ascii_case(name))
    }

    /// Whether the layer `name` is listed without its name.
    pub fn hides_name(&self, name: &str) -> bool {
        self.unnamed.iter().any(|n| n.eq_ignore_ascii_case(name))
    }
}

fn clamp_all<const N: usize>(sizes: [&mut f64; N]) {
    for size in sizes {
        *size = if size.is_finite() { size.clamp(0.0, MOST) } else { 0.0 };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_from_a_file_are_kept_within_a_page() {
        let mut marks = ScaleMarks { division: f64::NAN, bar: -3.0, gap: 1e300, ..Default::default() };
        marks.clamp();
        assert_eq!((marks.division, marks.bar, marks.gap, marks.subdivision), (0.0, 0.0, MOST, 5.0));
        let mut s = LegendSpacing { text_size: 0.0, class: f64::INFINITY, ..Default::default() };
        s.clamp();
        assert_eq!((s.text_size, s.class, s.item), (1.0, 0.0, 5.0));
    }
}
