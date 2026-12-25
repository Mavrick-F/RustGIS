//! Tests: each function against what Esri's reference says of it, the rules values follow, and
//! scripts meant to run for ever or fill the memory.

use super::*;
use crate::{Field, FieldType, GeometryType};
use rustgis_geom::Coord;

/// A table of made-up places in UTM zone 33N, held in it.
fn places() -> Dataset {
    let fields = vec![
        Field::new("NAME", FieldType::Text),
        Field::new("Pop", FieldType::Integer),
        Field::new("Area_km", FieldType::Double),
        Field::new("Seen", FieldType::DateTime),
        Field::new("t.Kind", FieldType::Text),
        Field::new("Empty", FieldType::Text),
    ];
    let mut ds = Dataset::new("places", GeometryType::Polygon, fields);
    ds.hold_as(Crs::Epsg(32633), Some(Crs::Epsg(32633))).unwrap();
    for (i, (name, pop, km, kind)) in
        [("Oak Hill", 1234, 12.5, "town"), ("Elm", 50, 3.25, "village"), ("Ash", 7000, 40.0, "town")].iter().enumerate()
    {
        let x = 500_000.0 + 1000.0 * i as f64;
        let ring = [(0.0, 0.0), (100.0, 0.0), (100.0, 200.0), (0.0, 200.0), (0.0, 0.0)];
        let ring = ring.iter().map(|(a, b)| Coord::new(x + a, 5_000_000.0 + b)).collect();
        ds.push(
            Some(Geometry::Polygon(vec![vec![ring]])),
            vec![
                crate::Value::Text(name.to_string()),
                crate::Value::Int(*pop),
                crate::Value::Float(*km),
                crate::Value::DateTime(DateTime::parse("2021-03-04 15:06:07").unwrap()),
                crate::Value::Text(kind.to_string()),
                crate::Value::Null,
            ],
        );
    }
    ds
}

fn run_with(src: &str, ctx: Context<'_>) -> Result<Value, EvalError> {
    let ds = places();
    let row = Row { ds: &ds, row: 0 };
    let layers = [("$layer", Arc::new(ds.clone())), ("Places", Arc::new(ds.clone()))];
    let ctx = Context { feature: Some(&row), layers: &layers, now: DateTime::parse("2024-02-29T10:00:00Z"), ..ctx };
    compile(src).unwrap_or_else(|e| panic!("{src}: {e}")).eval(&ctx)
}

fn run(src: &str) -> Value {
    run_with(src, Context { scale: Some(5000.0), ..Context::default() }).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn fails(src: &str) -> EvalError {
    match run_with(src, Context::default()) {
        Err(e) => e,
        Ok(v) => panic!("{src} gave {v:?}"),
    }
}

/// Each script gives the value beside it, written as JSON (a number, text or list).
#[track_caller]
fn all(cases: &[(&str, &str)]) {
    let mut wrong = Vec::new();
    for (src, want) in cases {
        let got = match run_with(src, Context { scale: Some(5000.0), ..Context::default() }) {
            Ok(Value::Text(t)) => format!("'{t}'"),
            Ok(Value::Null) => "null".into(),
            Ok(v) => v.to_text(),
            Err(e) => format!("{e}"),
        };
        if got != *want {
            wrong.push(format!("{src}\n   gives {got}\n   not   {want}"));
        }
    }
    assert!(wrong.is_empty(), "\n{}", wrong.join("\n"));
}

#[test]
fn values_follow_arcades_rules() {
    all(&[
        ("'1' + 1", "'11'"),
        ("1 + '1'", "'11'"),
        ("1 + 1", "2"),
        ("null + 1", "1"),
        ("null + 'a'", "'a'"),
        ("true + 1", "2"),
        ("true + 'x'", "'truex'"),
        ("'5' * '2'", "10"),
        ("'a' * 2", "NaN"),
        ("7 % 4", "3"),
        ("-7 % 4", "-3"),
        ("1 / 0", "Infinity"),
        ("0.1 + 0.2", "0.30000000000000004"),
        ("1e21", "1e+21"),
        ("0xFF", "255"),
        ("1 == '1'", "false"),
        ("null == null", "true"),
        ("null == ''", "false"),
        ("null == 0", "false"),
        ("'a' == 'A'", "false"),
        ("'a' != 'A'", "true"),
        ("1 === 1", "true"),
        ("'b' > 'a'", "true"),
        ("'10' < '9'", "true"),
        ("10 < '9'", "false"),
        ("null < 1", "true"),
        ("null >= null", "true"),
        ("null > null", "false"),
        ("6 & 3", "2"),
        ("6 | 3", "7"),
        ("6 ^ 3", "5"),
        ("~5", "-6"),
        ("1 << 4", "16"),
        ("-16 >> 2", "-4"),
        ("-1 >>> 28", "15"),
        ("!true", "false"),
        ("-'3'", "-3"),
        ("2 + 3 * 4", "14"),
        ("(2 + 3) * 4", "20"),
        ("true || 1 / 'x' == 2", "true"),
        ("1 > 2 ? 'a' : 2 > 1 ? 'b' : 'c'", "'b'"),
        ("`a${1 + 1}b${null}c`", "'a2bc'"),
        (r#"'it\'s' + "\n" + '\\'"#, "'it's\n\\'"),
        ("[1, 'a', null, true] + ''", r#"'[1,"a",null,true]'"#),
        ("[1, [2, 3]]", "[1,[2,3]]"),
        ("({a: 1, 'b c': [2]})", r#"{"a":1,"b c":[2]}"#),
    ]);
    assert_eq!(fails("if (1) { return 2 }").kind, ErrorKind::Value);
    assert_eq!(fails("1 && true").kind, ErrorKind::Value);
}

#[test]
fn statements_run_as_written() {
    all(&[
        ("var a = 1; a + 1", "2"),
        ("VAR A = 1\nReturn a", "1"),
        ("1; 2; 3", "3"),
        ("var a = 5;", "null"),
        ("return;", "null"),
        ("if (2 > 1) { 'yes' } else { 'no' }", "'yes'"),
        ("if (2 < 1) 'yes' else if (1 < 0) 'maybe' else 'no'", "'no'"),
        ("if (true) { var x = 3 } return x", "3"),
        ("var s = 0; for (var i = 0; i < 5; i++) { if (i == 2) continue; if (i == 4) break; s += i } s", "4"),
        ("var s = 0; for (var i = 0; i < 5; i++) { s += i } return s", "10"),
        ("var s = ''; for (var i in ['a', 'b']) { s += i } return s", "'01'"),
        ("var s = ''; for (var v of ['a', 'b']) { s += v } return s", "'ab'"),
        ("var s = ''; for (var k in {x: 1, y: 2}) { s += k } return s", "'xy'"),
        ("var n = 0; while (n < 7) { n += 2 } return n", "8"),
        ("function f(n) { if (n < 2) { return 1 } return n * f(n - 1) } f(5)", "120"),
        ("function f() { 5 } f()", "5"),
        ("var f = 2; function g(a, b) { var f = a - b; return f } g(5, 1) + f", "6"),
        ("var a = [1, 2]; a[2] = 3; a[0] += 5; a[-1]", "3"),
        ("var a = [1, 2]; a[0] = 9; a", "[9,2]"),
        ("var d = {}; d.x = 1; d['y'] = 2; d.X + d.y", "3"),
        ("var i = 1; i++ + ++i", "4"),
        ("var x = 10; x -= 1; x *= 2; x /= 3; x %= 4; x", "2"),
        ("/* a */ 1 // b", "1"),
        ("var a = [1, 2]; var b = a; Push(b, 3); Count(a)", "3"),
    ]);
    assert_eq!(fails("[1, 2][2]").kind, ErrorKind::Missing);
    assert_eq!(fails("({a: 1}).b").kind, ErrorKind::Missing);
    assert_eq!(fails("var a = 1;\n\nvar b = $feature['no' + 'pe'];").line, 3);
}

#[test]
fn text_functions() {
    all(&[
        ("Concatenate(['red', 'blue', 'green'], '/')", "'red/blue/green'"),
        ("Concatenate('a', 1, null, 'b')", "'a1b'"),
        ("Concatenate([1.5, 2.25], ', ', '0.00')", "'1.50, 2.25'"),
        ("Find('@', 'name@example.com')", "4"),
        ("Find('b', 'abcb', 2)", "3"),
        ("Find('z', 'abc')", "-1"),
        ("FromCharCode(65, 66)", "'AB'"),
        ("FromCodePoint(128512)", "'😀'"),
        ("ToCharCode('A')", "65"),
        ("ToCodePoint('😀')", "128512"),
        ("Left('the quick', 5)", "'the q'"),
        ("Right('the quick', 5)", "'quick'"),
        ("Left(12345, 2)", "'12'"),
        ("Mid('The quick brown fox', 4, 5)", "'quick'"),
        ("Mid('The quick', 4)", "'quick'"),
        ("Mid('abc', 9)", "''"),
        ("Lower('HELLO')", "'hello'"),
        ("Upper('Hello')", "'HELLO'"),
        ("Proper('the quick BROWN fox')", "'The Quick Brown Fox'"),
        ("Proper('the quick BROWN fox', 'firstword')", "'The quick brown fox'"),
        ("Replace('hello', 'l', 'L')", "'heLLo'"),
        ("Replace('hello', 'l', 'L', false)", "'heLlo'"),
        ("Split('a,b,,c', ',')", r#"["a","b","","c"]"#),
        ("Split('a,b,,c', ',', -1, true)", r#"["a","b","c"]"#),
        ("Split('a,b,c', ',', 2)", r#"["a","b"]"#),
        ("Split('abc', '')", r#"["a","b","c"]"#),
        ("Trim('  a b ')", "'a b'"),
        ("Count('héllo')", "5"),
        ("UrlEncode('a b&c')", "'a%20b%26c'"),
        ("UrlEncode({a: 1, b: 'x y'})", "'a=1&b=x%20y'"),
        ("ToHex(255)", "'FF'"),
        ("Count(Guid()) + Count(Guid('digits'))", "70"),
        ("UrlEncode({b: 1, a: 'x y'})", "'a=x%20y&b=1'"),
        ("StandardizeGuid('{A0B1C2D3-0000-1111-2222-333344445555}', 'digits')", "'a0b1c2d3000011112222333344445555'"),
        ("StandardizeGuid('a0b1c2d3000011112222333344445555', 'digits-hyphen-braces')", "'{a0b1c2d3-0000-1111-2222-333344445555}'"),
        ("StandardizeFilename('a/b:c|d<e')", "'a-b, c-d_e'"),
        ("'a' + TextFormatting.NewLine + 'b'", "'a\nb'"),
        ("TextFormatting.DoubleQuote", "'\"'"),
    ]);
}

#[test]
fn numbers_are_written_by_a_pattern() {
    all(&[
        ("Text(123456789.99, '#,###.#')", "'123,456,790'"),
        ("Text(123456789.99, '#,###.##')", "'123,456,789.99'"),
        ("Text(1234.5, '#,###.00')", "'1,234.50'"),
        ("Text(1234.567, '###0.0#')", "'1234.57'"),
        ("Text(.5, '#0%')", "'50%'"),
        // Zeros alone give as many digits as there are.
        ("Text(1234, '00')", "'34'"),
        ("Text(0.123, '#.#%')", "'12.3%'"),
        ("Text(5, '000')", "'005'"),
        ("Text(45.27, '$#,###.00')", "'$45.27'"),
        ("Text(-1234.5, '#,##0.0')", "'-1,234.5'"),
        ("Text(-5, '#0;(#0)')", "'(5)'"),
        ("Text(0, '#,###')", "'0'"),
        ("Text(1.005, '0.00')", "'1.00'"),
        ("Text(1.015, '0.0')", "'1.0'"),
        ("Text(2.5, '0')", "'3'"),
        ("Text(null, '0.0')", "''"),
        ("Text(7.5, '$#,##0.00')", "'$7.50'"),
        ("Text(1500)", "'1500'"),
        ("Text('abc', '0')", "'abc'"),
        ("Number('1,234.5', '#,###.##')", "1234.5"),
        ("Number('5%', '#%')", "0.05"),
        ("Number('12abc')", "NaN"),
        ("Number('')", "0"),
        ("Number(null)", "0"),
        ("Number(true)", "1"),
        ("Number(' 1e3 ')", "1000"),
        ("Number('inf')", "NaN"),
    ]);
}

#[test]
fn math_functions() {
    all(&[
        ("Abs(-2)", "2"),
        ("Round(2.5)", "3"),
        ("Round(-2.5)", "-2"),
        ("Round(1.005, 2)", "1.01"),
        ("Round(1234.5678, 2)", "1234.57"),
        ("Round('3.7')", "4"),
        ("Round(null)", "0"),
        ("Ceil(2136.0987, 2)", "2136.1"),
        ("Floor(2316.2562, 2)", "2316.25"),
        ("Floor(-1.5)", "-2"),
        ("Constrain(-3, 0, 10)", "0"),
        ("Constrain(553, 0, 10)", "10"),
        ("Pow(2, 10)", "1024"),
        ("Sqrt(9)", "3"),
        ("Log(1)", "0"),
        ("Exp(0)", "1"),
        ("Round(Sin(PI / 2), 6)", "1"),
        ("Round(Atan2(1, 1) * 4, 5)", "3.14159"),
        ("Round(Acos(-1) - PI, 9) + Asin(0) + Atan(0) + Tan(0) + Cos(0)", "1"),
        ("Max([23, 5, 654])", "654"),
        ("Min(23, 5, 654)", "5"),
        ("Max([])", "null"),
        ("Mean(1, 2, 3, 6)", "3"),
        ("Average([1, 3])", "2"),
        ("Sum(1, null, 3)", "4"),
        ("Round(Variance([12, 32, 27, 2, 98]), 6)", "1131.36"),
        ("Round(Stdev(23, 56, 123, 0), 4)", "46.3492"),
        ("IsNan(Number('a'))", "true"),
        ("IsNan('a')", "false"),
        ("Infinity > 1", "true"),
        ("Random() < 1", "true"),
        ("Random() == Random()", "false"),
    ]);
    // The same in each run: a map drawn again looks as it did.
    let first = run("Random()");
    assert_eq!(run("Random()"), first);
}

#[test]
fn logical_functions() {
    all(&[
        ("Boolean('true')", "true"),
        ("Boolean(0)", "false"),
        ("Decode(2, 1, 'one', 2, 'two', 'other')", "'two'"),
        ("Decode('2', 1, 'one', 2, 'two', 'other')", "'other'"),
        ("DefaultValue($feature.Empty, 'n/a')", "'n/a'"),
        ("DefaultValue(0, 'n/a')", "0"),
        ("DefaultValue({a: {b: 3}}, ['a', 'b'], 0)", "3"),
        ("DefaultValue({a: {b: 3}}, ['a', 'c'], 0)", "0"),
        ("DefaultValue([1], 5, 0)", "0"),
        ("IIf(1 < 2, 'below', 'above')", "'below'"),
        ("When(1 > 2, 'a', 2 > 1, 'b', 'c')", "'b'"),
        ("When(1 > 2, 'a', 'c')", "'c'"),
        ("IsEmpty('')", "true"),
        ("IsEmpty(null)", "true"),
        ("IsEmpty(' ')", "false"),
        ("IsEmpty([])", "false"),
        ("IsEmpty(0)", "false"),
        ("Equals('a', 'a')", "true"),
        ("TypeOf('')", "'String'"),
        ("TypeOf(1)", "'Number'"),
        ("TypeOf(Now())", "'Date'"),
        ("TypeOf([])", "'Array'"),
        ("TypeOf({})", "'Dictionary'"),
        ("TypeOf(null)", "'Null'"),
        ("TypeOf($feature)", "'Feature'"),
        ("TypeOf(Geometry($feature))", "'Polygon'"),
        ("Console('hello')", "null"),
        // What isn't picked isn't run.
        ("IIf(true, 1, [][5])", "1"),
        ("When(true, 1, [][5])", "1"),
    ]);
}

#[test]
fn array_and_dictionary_functions() {
    all(&[
        ("All([1, 2], isPos); function isPos(v) { return v > 0 }", "true"),
        ("Any([1, -2], isNeg); function isNeg(v) { return v < 0 }", "true"),
        ("None([1, 2], IsEmpty)", "true"),
        ("Map(['a', 'b'], Upper)", r#"["A","B"]"#),
        ("Filter([1, 2, 3], odd); function odd(v) { return v % 2 == 1 }", "[1,3]"),
        ("Reduce([1, 2, 3], add); function add(a, b) { return a + b }", "6"),
        ("Reduce([1, 2, 3], add, 10); function add(a, b) { return a + b }", "16"),
        ("Array(3, 'x')", r#"["x","x","x"]"#),
        ("Back([1, 2]) + Front([5, 6])", "7"),
        ("First([])", "null"),
        ("Top([5, 6, 7], 2)", "[5,6]"),
        ("Distinct([1, 2, 1, 'a', 'a'])", r#"[1,2,"a"]"#),
        ("Distinct('a', 'b', 'a')", r#"["a","b"]"#),
        ("Includes([1, 2], 2)", "true"),
        ("IndexOf(['a', 'b'], 'b')", "1"),
        ("IndexOf(['a'], 'z')", "-1"),
        ("var a = [1, 2, 3]; Erase(a, 1); a", "[1,3]"),
        ("var a = [1, 3]; Insert(a, 1, 2); a", "[1,2,3]"),
        ("var a = [1, 3]; var b = Pop(a); [a, b]", "[[1],3]"),
        ("var a = [1]; Resize(a, 3, 0); a", "[1,0,0]"),
        ("Reverse([1, 2, 3])", "[3,2,1]"),
        ("Slice([1, 2, 3, 4], 1, 3)", "[2,3]"),
        ("Slice([1, 2, 3, 4], -2)", "[3,4]"),
        ("Splice([1, 2], 3, [4])", "[1,2,3,4]"),
        ("Sort([23, 1, 7])", "[1,7,23]"),
        ("Sort(['b', 'a', 'C'])", r#"["C","a","b"]"#),
        ("Sort([1, 7, 3], down); function down(a, b) { return b - a }", "[7,3,1]"),
        ("Dictionary('a', 1, 'b', 2)", r#"{"a":1,"b":2}"#),
        ("Dictionary('{\"a\": [1]}').a[0]", "1"),
        ("FromJSON('[1, {\"x\": null}]')", r#"[1,{"x":null}]"#),
        ("HasKey({Fruit: 1}, 'fruit')", "true"),
        ("HasKey($feature, 'pop')", "true"),
        ("HasKey($feature, 'nope')", "false"),
        ("HasValue({a: {b: null}}, ['a', 'b'])", "false"),
        ("HasValue({a: {b: 1}}, ['a', 'b'])", "true"),
        ("Count([1, 2])", "2"),
        ("Text([1, 'a'])", r#"'[1,"a"]'"#),
    ]);
}

#[test]
fn date_functions() {
    all(&[
        ("Year(Date(1996, 10, 11))", "1996"),
        ("Month(Date(1996, 10, 11))", "10"),
        ("IsoMonth(Date(1996, 10, 11))", "11"),
        ("Day($feature.Seen)", "4"),
        ("Hour($feature.Seen) + ':' + Minute($feature.Seen) + ':' + Second($feature.Seen)", "'15:6:7'"),
        ("Millisecond(Date(2020, 0, 1, 0, 0, 0, 25))", "25"),
        ("Weekday(Date(2024, 1, 29))", "4"),
        ("IsoWeekday(Date(2024, 2, 3))", "7"),
        ("Week(Date(1974, 4, 28))", "21"),
        ("Week(Date(1945, 5, 11), 3)", "23"),
        ("IsoWeek(Date(1974, 4, 28))", "22"),
        ("IsoYear(Date(1978, 0, 1))", "1977"),
        ("Text(Date(2020, 0, 31), 'M/D/YYYY')", "'1/31/2020'"),
        ("Text($feature.Seen, 'MMMM D, Y')", "'March 4, 2021'"),
        ("Text($feature.Seen, 'ddd, DD MMM YY')", "'Thu, 04 Mar 21'"),
        ("Text($feature.Seen, 'M/D/YYYY h:mm A')", "'3/4/2021 3:06 PM'"),
        ("Text($feature.Seen, 'HH:mm:ss')", "'15:06:07'"),
        ("Text(DateAdd(Date(2020, 0, 31), 1, 'months'), 'Y-MM-DD')", "'2020-02-29'"),
        ("Text(DateAdd(Date(2020, 0, 31), 1.5, 'days'), 'Y-MM-DD HH')", "'2020-02-01 12'"),
        ("Text(DateAdd(Date(2020, 0, 31), -1, 'year'), 'Y')", "'2019'"),
        ("DateDiff(Date(2020, 0, 3), Date(2020, 0, 1), 'days')", "2"),
        ("DateDiff(Date(2020, 0, 1), Date(2020, 0, 3), 'hours')", "-48"),
        ("DateDiff(Date(2021, 0, 1), Date(2020, 0, 1), 'years')", "1"),
        ("DateDiff(Date(2020, 0, 1), Date(2020, 0, 1, 0, 0, 1))", "-1000"),
        ("Number(Date(1970, 0, 2))", "86400000"),
        ("Date(null) == Date(0)", "true"),
        ("Year(null)", "null"),
        ("Text(Today(), 'Y-MM-DD HH')", "'2024-02-29 00'"),
        ("Hour(Now()) + Hour(Timestamp())", "20"),
        ("Text(DateOnly(2020, 5, 1))", "'2020-06-01'"),
        ("Day(DateAdd(DateOnly(2020, 5, 1), 1, 'days'))", "2"),
        ("Hour(Time(14, 30))", "14"),
        ("Text(Time(14, 30), 'h:mm A')", "'2:30 PM'"),
        ("Date(2020, 0, 1) < Date(2020, 0, 2)", "true"),
        ("Date(2020, 0, 1) == Date(2020, 0, 1)", "true"),
        ("TimeZone(Now())", "'UTC'"),
        ("TimeZoneOffset(ChangeTimeZone(Now(), '+02:00'))", "7200000"),
        ("Hour(ToUTC(ChangeTimeZone(Now(), '+02:00')))", "10"),
        ("Year(Date('2015-06-01T00:00:00Z'))", "2015"),
    ]);
    assert_eq!(fails("Date(2020, 12, 1)").kind, ErrorKind::Value);
    assert_eq!(fails("DateAdd(Now(), 1, 'moons')").kind, ErrorKind::Value);
}

#[test]
fn geometry_functions() {
    let square = "var s = Polygon({rings: [[[0,0],[0,10],[10,10],[10,0],[0,0]]], spatialReference: {wkid: 32633}});";
    let other = "var t = Polygon({rings: [[[5,0],[5,10],[15,10],[15,0],[5,0]]], spatialReference: {wkid: 32633}});";
    let line = "var l = Polyline({paths: [[[0,0],[3,4],[3,10]]], spatialReference: {wkid: 32633}});";
    let p = "function P(x, y) { return Point({x: x, y: y, spatialReference: {wkid: 32633}}) }";
    let with: Vec<(String, &str)> = [
        ("Area($feature)", "20000"),
        ("Area($feature, 'hectares')", "2"),
        ("Round(Area(s, 'square-kilometers') * 1000000, 6)", "100"),
        ("Length(s)", "40"),
        ("Length(l)", "11"),
        ("Length(l, 'feet') > 36", "true"),
        ("Round(AreaGeodetic($feature, 'square-meters') / 100)", "200"),
        ("Round(LengthGeodetic($feature, 'meters'))", "600"),
        ("Centroid(s).x", "5"),
        ("LabelPoint(s).y", "5"),
        ("Extent(l).ymax", "10"),
        ("Extent(l).width", "3"),
        ("Geometry($feature).extent.xmin", "500000"),
        ("Geometry($feature).spatialReference.wkid", "32633"),
        ("Geometry($feature).type", "'polygon'"),
        ("Count(Geometry($feature).rings[0])", "5"),
        ("RingIsClockwise(s.rings[0])", "true"),
        ("l.paths[0][1].y", "4"),
        ("P(1, 2).z", "null"),
        ("Distance(P(0, 0), P(3, 4))", "5"),
        ("Distance(P(0, 0), P(3, 4), 'centimeters')", "500"),
        ("Distance(s, P(13, 14))", "5"),
        ("Contains(s, P(5, 5))", "true"),
        ("Within(P(5, 5), s)", "true"),
        ("Intersects(s, t)", "true"),
        ("Overlaps(s, t)", "true"),
        ("Disjoint(s, P(50, 5))", "true"),
        ("Touches(s, P(0, 5))", "true"),
        ("Crosses(s, Polyline({paths: [[[-5, 5], [15, 5]]], spatialReference: {wkid: 32633}}))", "true"),
        ("EnvelopeIntersects(s, t)", "true"),
        ("Relate(s, P(5, 5), 'T********')", "true"),
        ("Round(Area(Intersection(s, t)), 3)", "50"),
        ("Round(Area(Union(s, t)), 3)", "150"),
        ("Round(Area(Union([s, t])), 3)", "150"),
        ("Round(Area(Difference(s, t)), 3)", "50"),
        ("Round(Area(SymmetricDifference(s, t)), 3)", "100"),
        ("Round(Length(Clip(l, s)), 3)", "11"),
        ("Round(Length(Clip(l, Extent(t))), 3)", "0"),
        ("Intersection(s, P(50, 50))", "null"),
        ("Round(Area(Buffer(P(0, 0), 10)))", "314"),
        ("Round(Area(Buffer(s, 1, 'meters')))", "143"),
        ("Round(Area(Buffer(s, -1)))", "64"),
        ("Round(Area(Buffer(l, 1)))", "25"),
        ("Count(Densify(l, 1).paths[0])", "12"),
        ("Count(Generalize(Densify(l, 1), 0.1).paths[0])", "3"),
        ("Round(Rotate(P(1, 0), 90, P(0, 0)).y, 9)", "1"),
        ("Angle(P(0, 0), P(0, 1))", "90"),
        ("Bearing(P(0, 0), P(1, 0))", "90"),
        ("Angle(P(1, 0), P(0, 0), P(0, 1))", "90"),
        ("Count(MultiPartToSinglePart(Polyline({paths: [[[0,0],[1,1]], [[2,2],[3,3]]]})))", "2"),
        ("Area(ConvexHull(l))", "9"),
        ("NearestCoordinate(s, P(13, 14)).distance", "5"),
        ("NearestVertex(l, P(3, 5)).coordinate.y", "4"),
        ("DistanceToCoordinate(l, 6).coordinate.y", "5"),
        ("PointToCoordinate(l, P(9, 6)).distanceAlong", "7"),
        ("Equals(s, Polygon({rings: [[[0,0],[0,5],[0,10],[10,10],[10,0],[0,0]]], spatialReference: {wkid: 32633}}))", "true"),
        ("TypeOf(Extent(s))", "'Extent'"),
        ("Area(Extent({xmin: 0, ymin: 0, xmax: 2, ymax: 3}))", "6"),
        ("var f = Feature(s, 'a', 1); SetGeometry(f, t); Extent(f).xmax + f.a", "16"),
    ]
    .iter()
    .map(|(src, want)| (format!("{p} {square} {other} {line} {src}"), *want))
    .collect();
    all(&with.iter().map(|(s, w)| (s.as_str(), *w)).collect::<Vec<_>>());
    all(&[
        (
            "Round(DistanceGeodetic(Point({x: 0, y: 0, spatialReference: {wkid: 4326}}), Point({x: 1, y: 0, spatialReference: {wkid: 4326}}), 'kilometers'), 1)",
            "111.3",
        ),
        ("Area(null)", "0"),
        ("Intersects(null, null)", "false"),
    ]);
    // A planar measure in metres has no meaning in degrees.
    assert_eq!(fails("Length(Polyline({paths: [[[0,0],[1,1]]], spatialReference: {wkid: 4326}}), 'meters')").kind, ErrorKind::Value);
}

#[test]
fn tables() {
    all(&[
        ("Count($layer)", "3"),
        ("Count(FeatureSetByName($datastore, 'places'))", "3"),
        ("Count(Filter($layer, 'Pop > 100'))", "2"),
        ("var least = 100; var k = 'town'; Count(Filter($layer, 'Pop > @least AND \"t.Kind\" = @k'))", "2"),
        ("function f(n) { return Count(Filter($layer, 'Pop > @n')) } f(5000)", "1"),
        ("First(OrderBy($layer, 'Pop DESC')).NAME", "'Ash'"),
        ("var s = ''; for (var f in Top(OrderBy($layer, 'NAME'), 2)) { s += f.NAME } return s", "'AshElm'"),
        ("Sum($layer, 'Pop')", "8284"),
        ("Max($layer, 'Area_km')", "40"),
        ("Mean(Filter($layer, 'Pop < 0'), 'Pop')", "null"),
        ("Count(Distinct($layer, 't.Kind'))", "2"),
        ("First(GroupBy($layer, 't.Kind', {name: 'n', expression: 'Pop', statistic: 'SUM'})).n", "8234"),
        ("Count(Intersects($layer, Buffer($feature, 10)))", "1"),
        ("Count(Contains($feature, $layer))", "1"),
        ("Area($layer)", "60000"),
        ("Schema($layer).fields[1].name", "'Pop'"),
        (
            "Sum(FeatureSet({fields: [{name: 'a', type: 'esriFieldTypeDouble'}], geometryType: '', features: \
             [{attributes: {a: 1.5}}, {attributes: {a: 2}}]}), 'a')",
            "3.5",
        ),
    ]);
    assert_eq!(fails("FeatureSetByName($map, 'other')").kind, ErrorKind::Unsupported);
    assert_eq!(fails("Filter($layer, 'nope = 1')").kind, ErrorKind::Value);
}

#[test]
fn coded_values_come_with_the_layer() {
    let codes = Codes::from_json(
        r#"{"domains": [{"field": "pop", "codes": [[1234, "Mid"], [50, "Low"]]},
            {"field": "t.Kind", "subtype": 1234, "codes": [["town", "A town"]]}],
            "subtypeField": "Pop", "subtypes": [[1234, "Main"]]}"#,
    )
    .unwrap();
    assert_eq!(Codes::from_json(&codes.to_json()).unwrap(), codes);
    let text = |src: &str| run_with(src, Context { codes: Some(&codes), ..Context::default() }).unwrap().to_text();
    assert_eq!(text("DomainName($feature, 'Pop')"), "Mid");
    assert_eq!(text("DomainName($feature, 'Pop', 50)"), "Low");
    assert_eq!(text("DomainCode($feature, 'Pop', 'Low')"), "50");
    assert_eq!(text("DomainName($feature, 't.Kind')"), "A town");
    assert_eq!(text("SubtypeName($feature)"), "Main");
    assert_eq!(text("SubtypeCode($feature)"), "1234");
    assert_eq!(text("Subtypes($feature).subtypes[0].name"), "Main");
    assert_eq!(text("Domain($feature, 'Pop').codedValues[1].code"), "50");
    assert_eq!(fails("DomainName($feature, 'Pop')").kind, ErrorKind::Unsupported);
    for bad in ["", "[]", r#"{"domains": 1}"#, r#"{"domains": [{"codes": []}]}"#, r#"{"subtypes": [[1]]}"#] {
        assert!(Codes::from_json(bad).is_err(), "{bad}");
    }
}

#[test]
fn a_program_says_what_it_reads() {
    let p = compile("var x = $feature.NAME + $feature['t.Kind'] + $feature.name; if (HasKey($feature, 'c')) x += Area($feature)").unwrap();
    assert_eq!(p.fields().collect::<Vec<_>>(), ["NAME", "t.Kind"]);
    assert_eq!(p.asked_fields().collect::<Vec<_>>(), ["c"]);
    assert!(p.uses_geometry() && !p.reads_all_fields() && !p.uses_scale() && !p.uses_codes());
    assert!(compile("var f = 'a'; $feature[f]").unwrap().reads_all_fields());
    assert!(!compile("$feature.a").unwrap().uses_geometry());
    assert!(compile("$view.scale > 5").unwrap().uses_scale());
    assert!(compile("AreaGeodetic($feature)").unwrap().uses_geodetic_area());
    assert!(compile("DomainName($feature, 'a')").unwrap().uses_codes());
    assert_eq!(compile("$map; $value").unwrap().globals().collect::<Vec<_>>(), ["map", "value"]);
    assert_eq!(compile("Now()").unwrap().approximations().len(), 1);
    assert!(compile("$feature.a").unwrap().approximations().is_empty());
}

#[test]
fn what_is_missing_is_named() {
    let e = compile("var p = Portal('https://example.com'); FeatureSetByPortalItem(p, 'x', 0); Portal('b')").unwrap_err();
    assert_eq!(e, CompileError::Unsupported(vec!["Portal".into(), "FeatureSetByPortalItem".into()]));
    let p = read("IIf(true, 1, Portal('x'))").unwrap();
    assert_eq!(p.unsupported(), ["Portal"]);
    assert_eq!(p.eval(&Context::default()).unwrap(), Value::Number(1.0));
    assert_eq!(read("Portal('x')").unwrap().eval(&Context::default()).unwrap_err().kind, ErrorKind::Unsupported);
    assert_eq!(compile("import {a} from 'x'; a()").unwrap_err(), CompileError::Import { line: 1 });
    for name in unsupported_functions() {
        assert_eq!(compile(&format!("{name}()")).unwrap_err(), CompileError::Unsupported(vec![name.into()]));
        assert!(!supported_functions().any(|f| f.eq_ignore_ascii_case(name)), "{name}");
    }
}

#[test]
fn what_is_wrongly_written_is_refused() {
    for src in [
        "",
        "// only a comment",
        "1 +",
        "var",
        "foo",
        "Upperr('a')",
        "Left('a')",
        "'open",
        "/* open",
        "`${1`",
        "(1",
        "[1, 2",
        "{a: 1",
        "if (true",
        "break",
        "var if = 1",
        "function f() { function g() {} }",
        "function f() {} function F() {} 1",
        "[ORIENT]",
        "1 = 2",
        "$feature.a = 1 2",
        "#",
    ] {
        assert!(matches!(compile(src), Err(CompileError::Syntax { .. })), "{src}: {:?}", compile(src));
    }
    let e = compile("1;\nUpperr('a')").unwrap_err().to_string();
    assert!(e.contains("line 2") && e.contains("Upper"), "{e}");
}

/// Scripts that would run for ever, recurse without end or fill the memory stop with an error, on a
/// thread with a small stack.
#[test]
fn hostile_scripts_end() {
    let scripts = [
        "while (true) {}".to_string(),
        "for (;;) {}".into(),
        "function f() { return f() } f()".into(),
        "function f(n) { return [f(n + 1)] } f(0)".into(),
        "var s = 'aaaaaaaa'; while (true) { s += s }".into(),
        "var a = []; while (true) { Push(a, 'x') }".into(),
        "var a = [1]; for (var v of a) { Push(a, v) }".into(),
        "var a = []; a[0] = a; Text(a)".into(),
        "var a = []; a[0] = a; a".into(),
        "var a = [1, 1]; while (true) { a = [a, a, a, a]; Text(a) }".into(),
        "Array(1e9, 1)".into(),
        "var a = Array(100000, 1); for (var i = 0; i < 1000; i++) { Splice(a, a) }".into(),
        "Replace(Concatenate(Array(9999, 'aaa')), 'a', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaa')".into(),
        "var a = Array(90000, 1); while (true) { IndexOf(a, 2) }".into(),
        "var d = {}; for (var i = 0; true; i++) { d['k' + i] = i }".into(),
        "function c(a, b) { return Sort([2, 1], c) } Sort([2, 1], c)".into(),
        "Densify(Polyline({paths: [[[0, 0], [1e9, 1e9]]]}), 1e-9)".into(),
        "Split(Concatenate(Array(9999, 'aaa')), '')[50000]".into(),
        "Buffer(Polyline({paths: [[[0, 0], [1/0, 1]]]}), 1)".into(),
    ];
    let start = std::time::Instant::now();
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            for s in &scripts {
                fails(s);
            }
            // Deep nesting is refused, or runs.
            for (open, close) in [("(", ")"), ("[", "]"), ("[{a:", "}]"), ("Abs(", ")"), ("!", ""), ("- ", ""), ("`${", "}`"), ("1+(", ")")]
            {
                let n = 20_000;
                assert!(compile(&format!("{}1{}", open.repeat(n), close.repeat(n))).is_err(), "{open}");
                let n = 25;
                let nested = format!("{}true{}", open.repeat(n), close.repeat(n));
                if compile(&nested).is_ok() {
                    let _ = run_with(&nested, Context::default());
                }
            }
            assert!(compile(&"if (true) { ".repeat(20_000)).is_err());
            // Long, but not deep.
            assert_eq!(run(&format!("1{}", "+1".repeat(2_000))), Value::Number(2_001.0));
            // Functions that nest their calls as deeply as they may.
            let deep = "function f(n) { if (n == 0) { return 0 } else { if (true) { return Abs(Abs(Abs(1 + f(n - 1)))) } } } f(60)";
            let _ = run_with(deep, Context::default());
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}

#[test]
fn sorting_with_a_function_that_makes_no_sense_ends() {
    let v = run("Sort([3, 1, 2, 5, 4, 9, 8], r); function r(a, b) { return Random() - 0.5 }");
    assert!(matches!(v, Value::Array(a) if a.len() == 7));
}

#[test]
fn plain_scripts_are_plain_expressions() {
    for (src, want) in [
        ("$feature.NAME", Some("NAME")),
        ("return $feature.NAME;", Some("NAME")),
        ("$feature['a.b']", Some("\"a.b\"")),
        ("$feature.like", Some("\"like\"")),
        ("'it\\'s'", Some("'it''s'")),
        ("12.5", Some("12.5")),
        ("$feature.a + 1", None),
        ("var a = 1", None),
        ("Portal('x')", None),
    ] {
        assert_eq!(to_sql(src).as_deref(), want, "{src}");
    }
    assert_eq!(to_expression("'a' + 1"), "arcade('''a'' + 1')");
}

#[test]
fn fields_can_be_renamed() {
    let rename = |n: &str| (n.eq_ignore_ascii_case("t.name")).then(|| "na\"me".to_string());
    let src = "$feature['t.NAME'] + $feature.other + HasKey($feature, \"t.name\") // t.NAME";
    assert_eq!(rename_fields(src, rename).unwrap(), "$feature[\"na\\\"me\"] + $feature.other + HasKey($feature, \"na\\\"me\") // t.NAME");
    assert_eq!(rename_fields("$feature.old", |_| Some("a.b".into())).unwrap(), "$feature[\"a.b\"]");
    assert_eq!(rename_fields("$feature.old", |_| None).unwrap(), "$feature.old");
}

/// What Esri's function reference added since, and arguments few scripts give.
#[test]
fn later_functions_and_arguments() {
    all(&[
        ("GetKeys({b: 1, a: 2, C: 3})", r#"["C","a","b"]"#),
        ("GetValues({b: 1, a: 2})", "[2,1]"),
        ("Product(2, 3, 4)", "24"),
        ("Product([])", "1"),
        ("Product()", "1"),
        ("Product([[2]])", "NaN"),
        ("Sign(-7)", "-1"),
        ("1 / Sign(-0.0)", "-Infinity"),
        ("Sign('x')", "NaN"),
        ("Log(1000, 10)", "3"),
        ("Log(5, 1)", "NaN"),
        ("Log(-5, 2)", "NaN"),
        ("Mean()", "0"),
        ("IsEmpty([])", "false"),
        ("IsEmpty([], true)", "true"),
        ("IsEmpty({}, true)", "true"),
        ("IsEmpty({a: null}, true)", "false"),
        ("IsEmpty(Filter($layer, 'Pop < 0'), true)", "true"),
        ("var d = {a: {b: 1}}; var e = Dictionary(d, true); e.a.b = 2; d.a.b", "1"),
        ("var d = {a: {b: 1}}; var e = Dictionary(d, false); e.a.b = 2; d.a.b", "2"),
        (
            "FeatureInFilter($feature, 'Pop > 1000 AND Kind IS NULL')",
            "Arcade, line 1: the clause 'Pop > 1000 AND Kind IS NULL' can't be read: no field named 'Kind'",
        ),
        ("FeatureInFilter($feature, 'Pop > 1000')", "true"),
        ("FeatureInFilter($feature, 'Pop > 5000')", "false"),
        ("FeatureInFilter($feature, '')", "true"),
        ("FeatureInFilter(null, '')", "false"),
        ("FeatureInFilter(Feature(null, 'n', 5), 'n = 5')", "true"),
        ("Count(Distinct($layer, {name: 'Big', expression: 'Pop > 1000'}))", "2"),
        ("Centroid([[0, 0], [2, 0], [4, 6]]).x", "2"),
        ("Centroid($feature, 'nearest')", "Arcade, line 1: Centroid has no algorithm 'nearest'"),
        ("Contains($feature, Centroid($feature, 'labelPoint'))", "true"),
        ("LengthGeodetic($feature, 'meters', 'Geodesic') == LengthGeodetic($feature, 'meters')", "true"),
    ]);
    assert_eq!(fails("LengthGeodetic($feature, 'meters', 'Loxodrome')").kind, ErrorKind::Unsupported);
}

/// What Esri's function reference says of each function besides its examples: options, empty and
/// null input, and what is an error (developers.arcgis.com/arcade/function-reference).
#[test]
fn functions_do_what_the_reference_says() {
    all(&[
        ("[Abs(null), Abs(-3.5), Sqrt(16), Pow(2, -1), Exp(0)]", "[0,3.5,4,0.5,1]"),
        (
            "[IsNan(Acos(2)), IsNan(Asin(-1.5)), IsNan(Log(-1, 10)), IsNan(Log(8, 1)), IsNan(Log(8, 0)), IsNan(Log(8, 'x'))]",
            "[true,true,true,true,true,true]",
        ),
        ("[Log(8, 2), Log(1000, 10), Log(1)]", "[3,3,0]"),
        ("[Ceil(1.234, 1), Floor(-1.234, 2), Round(1234.5, -2), Ceil(1201, -2), Floor(1299, -2)]", "[1.3,-1.24,1200,1300,1200]"),
        ("[Sign(-7), Sign(0), Sign(0.2), IsNan(Sign('x'))]", "[-1,0,1,true]"),
        ("[Product(), Product([]), IsNan(Product([2, 'x'])), Product(2, 3, 4)]", "[1,1,true,24]"),
        ("[Variance([1, 2, 3, 4]), Stdev(2, 4), Mean([1, 2]), Average(1, 2, 6)]", "[1.25,1,1.5,3]"),
        ("[Constrain(5, 7, 9), Constrain(10, 7, 9), Constrain(8, 7, 9)]", "[7,9,8]"),
        ("[IsNan(0 / 0), IsNan(Infinity * 0), IsNan(Number('abc')), IsNan(4)]", "[true,true,true,false]"),
        ("[Number('1,234.5', '#,###.0'), Number('45%', '##%')]", "[1234.5,0.45]"),
        ("[Boolean('true'), Boolean('FALSE'), Boolean(1), Boolean(0)]", "[true,false,true,false]"),
        ("Decode(5, 1, 'a', 2, 'b', 'none') + Decode('x', 'x', 1, 2)", "'none1'"),
        ("[DefaultValue('', 'd'), DefaultValue(null, 'd'), DefaultValue(0, 'd'), DefaultValue([], 'd')]", "[\"d\",\"d\",0,[]]"),
        (
            "[DefaultValue([1, null], 1, 9), DefaultValue([1], 4, 9), DefaultValue({a: ''}, 'a', 9), DefaultValue({a: {b: [3]}}, ['a', 'b', 0], 9)]",
            "[9,9,9,3]",
        ),
        ("var a = [1]; [Equals(a, a), Equals([1], [1]), Equals('a', 'a'), Equals({}, {})]", "[true,false,true,false]"),
        (
            "[IsEmpty(null), IsEmpty(''), IsEmpty([]), IsEmpty({}), IsEmpty([], true), IsEmpty({}, true), IsEmpty([1], true), IsEmpty(0)]",
            "[true,true,false,false,true,true,false,false]",
        ),
        (
            "[TypeOf([]), TypeOf('a'), TypeOf(1), TypeOf(true), TypeOf({}), TypeOf(Now()), TypeOf(TypeOf), TypeOf(DateOnly()), TypeOf(Time())]",
            "[\"Array\",\"String\",\"Number\",\"Boolean\",\"Dictionary\",\"Date\",\"Function\",\"DateOnly\",\"Time\"]",
        ),
        ("When(false, 1, 2 > 1, 'yes', 3)", "'yes'"),
        ("[GdbVersion($feature), TimeReceived($feature)]", "[\"\",null]"),
        ("Concatenate([1.5, 2], '; ', '0.00') + Concatenate(['a', null, 'b'], '-')", "'1.50; 2.00a--b'"),
        ("[Find('b', 'abcb'), Find('b', 'abcb', 2), Find('*', 'abc'), Find('a', 'abc', 1)]", "[1,3,-1,-1]"),
        ("FromCharCode(72, 105) + FromCodePoint(128512) + FromCharCode(55357, 56832)", "'Hi😀😀'"),
        ("[ToCharCode('Az', 1), ToCodePoint('😀'), ToCodePoint('😀', 1), ToCharCode('😀')]", "[122,128512,56832,55357]"),
        ("Left('abc', 9) + Right('abc', 2) + Mid('abcdef', 2) + Mid(12345, 1, 2) + Left('abc', 0)", "'abcbccdef23'"),
        ("Proper('the RIVER bank') + Proper('the river bank', 'firstword')", "'The River BankThe river bank'"),
        ("Replace('a-a-a', 'a', 'b') + Replace('a-a-a', 'a', 'b', false)", "'b-b-bb-a-a'"),
        ("[Split('a,,b', ','), Split('a,,b', ',', -1, true), Split('a,b,c', ',', 2)]", "[[\"a\",\"\",\"b\"],[\"a\",\"b\"],[\"a\",\"b\"]]"),
        ("StandardizeFilename('a/b\\\\c|d*e<f>g?h:i')", "'a-b-c-d_e_f_g_h, i'"),
        ("Trim('  a b ') + Upper('é') + Lower('É')", "'a bÉé'"),
        ("UrlEncode('a b/ü&')", "'a%20b%2F%C3%BC%26'"),
        ("[Array(2), Array(2, 7), Array([1, 2])]", "[[null,null],[7,7],[1,2]]"),
        ("var a = [[1]]; var b = Array(a); var c = Array(a, true); a[0][0] = 5; [b, c]", "[[[5]],[[1]]]"),
        ("var a = {x: [1]}; var b = Dictionary(a); var c = Dictionary(a, true); a.x[0] = 5; [b.x, c.x]", "[[5],[1]]"),
        ("[First([]), First([4]), Back([1, 2]), Front([1, 2]), Top([1, 2, 3], 2), Top([1], 5)]", "[null,4,2,1,[1,2],[1]]"),
        ("[Distinct(1, 1, 'a', 'a'), Distinct([2, 1, 2])]", "[[1,\"a\"],[2,1]]"),
        ("var a = [1, 2, 3]; Erase(a, -2); Insert(a, 2, 9); Insert(a, 0, 8); a", "[8,1,3,9]"),
        ("var a = [1, 2, 3]; Resize(a, 4); Resize(a, 5, 0); var b = [1, 2]; Resize(b, 1); [a, b]", "[[1,2,3,null,0],[1]]"),
        ("var a = [1, 2]; [Pop(a), Push(a, 7), a]", "[2,2,[1,7]]"),
        ("function f(a, b) { return a - b } [Reduce([9, 2, 3], f), Reduce([1, 2], f, 10)]", "[4,7]"),
        ("[Slice([1, 2, 3, 4], 1, -1), Slice([1, 2, 3], -2), Slice([1, 2], 5), Slice([1, 2])]", "[[2,3],[2,3],[],[1,2]]"),
        (
            "[Sort([10, 9, null, 1]), Sort(['b', 'B', 'a']), Sort([{b: 2}, {a: 1}])]",
            "[[1,9,10,null],[\"B\",\"a\",\"b\"],[{\"b\":2},{\"a\":1}]]",
        ),
        ("[Splice(1, [2, 3], 'x'), Splice()]", "[[1,2,3,\"x\"],[]]"),
        (
            "[HasValue([1, null], 0), HasValue([1, null], 1), HasValue([1], 3), HasValue({a: [{b: 1}]}, ['a', 0, 'b']), HasValue({a: 1}, ['a', 'b'])]",
            "[true,false,false,true,false]",
        ),
        (
            "var d = {b: 1, a: null}; Insert(d, 'c', 3); Insert(d, 'b', 2); var k = GetKeys(d); Erase(d, 'c'); [k, GetValues(d), HasKey(d, 'a'), HasValue(d, 'a'), HasKey(d, 'c'), Count(d)]",
            "[[\"a\",\"b\",\"c\"],[null,2],true,false,false,2]",
        ),
        ("[FromJSON('[1, \"a\", {\"b\": true}]')[2].b, FromJSON('4.5'), FromJSON('\"x\"'), FromJSON('false')]", "[true,4.5,\"x\",false]"),
        ("Dictionary('a', 1, 'b', [2]).b[0] + Dictionary('{\"q\": 3}').q", "5"),
        (
            "[Any([], IsEmpty), All([], IsEmpty), None([], IsEmpty), Filter([1, null], IsEmpty), Map([-1, 2], Abs)]",
            "[false,true,true,[null],[1,2]]",
        ),
        ("[Includes([1, 'a'], 'a'), IndexOf([1, 'a'], 'b'), IndexOf([1, 'a'], 'a')]", "[true,-1,1]"),
    ]);
    for script in [
        "Back([])",
        "Front([])",
        "Pop([])",
        "Insert([1], 5, 2)",
        "Erase([1], 4)",
        "StandardizeGuid('4e6f776dc2984b4b86a457103b4d0f4a', 'other')",
    ] {
        fails(script);
    }
}

#[test]
fn zones_and_their_letters() {
    all(&[
        ("Text(ChangeTimeZone(Now(), '-03:30'), 'Z ZZ ZZZ')", "'-3:30 -03:30 -0330'"),
        ("Text(ChangeTimeZone(Now(), '+11:00'), 'Z ZZZZ')", "'+11 UTC+11:00'"),
        ("Text(Now(), 'ZZZZ')", "'UTC'"),
        ("Text(Date(2024, 2, 3), 'd')", "'7'"),
        ("Text(Date(2024, 2, 4), 'd')", "'1'"),
        ("TimeZone(ChangeTimeZone(Now(), '+02:00'))", "'+02:00'"),
        // Zones of the IANA database, with their summer time.
        ("TimeZone(Date(2024, 6, 1, 0, 0, 0, 0, 'europe/berlin'))", "'Europe/Berlin'"),
        ("TimeZoneOffset(Date(2024, 6, 1, 0, 0, 0, 0, 'Europe/Berlin'))", "7200000"),
        (
            "Text(ChangeTimeZone(Date(2024, 0, 1, 12, 0, 0, 0, 'UTC'), 'America/Denver'), 'H ZZ ZZZZ | ZZZZZ')",
            "'5 -07:00 MST | Mountain Standard Time'",
        ),
        (
            "var d = Date(2024, 2, 9, 12, 0, 0, 0, 'America/New_York'); var e = DateAdd(d, 1, 'days'); [Hour(e), DateDiff(e, d, 'hours'), Hour(DateAdd(d, 24, 'hours')), Hour(DateAdd(d, 1, 'months'))]",
            "[12,23,13,12]",
        ),
        ("Text(Time(8119800)) + Text(Time(8119000))", "'02:15:19.80002:15:19'"),
        // A date of no zone keeps its clock when it is given one.
        ("Hour(ChangeTimeZone(Date(2024, 2, 4, 8, 0, 0, 0, 'unknown'), '+02:00'))", "8"),
        // One made without a zone is in the scripts' own, UTC, as is one read from text.
        (
            "[TimeZone(Date(2024, 2, 4)), Hour(Date('2024-03-04T08:00:00+02:00')), Hour(ChangeTimeZone(Date(2024, 2, 4, 8), '+02:00'))]",
            "[\"UTC\",6,10]",
        ),
        ("TimeZone(ChangeTimeZone(Now(), 'unknown'))", "'Unknown'"),
        // And is in the zone of the other, or the one named.
        ("DateDiff(Date(2024, 2, 4, 8, 0, 0, 0, 'unknown'), Date(2024, 2, 4, 5, 0, 0, 0, '-05:00'), 'hours')", "3"),
        ("DateDiff(Date(2024, 2, 4, 8, 0, 0, 0, 'unknown'), Date(2024, 2, 4, 5, 0, 0, 0, '-05:00'), 'hours', '-08:00')", "6"),
    ]);
}

#[test]
fn directions() {
    let from = |v: &str, a: &str, d: &str| format!("ConvertDirection({v}, {{angleType: '{a}', directionType: '{d}'}}, ");
    let value = |a: &str, d: &str| format!("{{outputType: 'value', angleType: '{a}', directionType: '{d}'}})");
    let text = |d: &str, f: &str| format!("{{outputType: 'text', directionType: '{d}', format: '{f}'}})");
    let cases = [
        (from("210", "degrees", "north") + &value("degrees", "quadrant"), r#"["S",30,"W"]"#),
        (from("210", "degrees", "north") + &value("degrees", "south"), "30"),
        (from("210", "degrees", "north") + &value("gons", "polar"), "266.66666666667"),
        (from("['S', 10, 30, 0, 'E']", "dms", "quadrant") + &value("degrees", "north"), "169.5"),
        (from("'N 10-30-00 W'", "DMS", "Quadrant") + &value("DMS", "North"), "[349,30,0]"),
        (from("45.5125", "degrees", "north") + &text("north", "dd-mm-ss.s"), "'45-30-45.0'"),
        (from("45.999999", "degrees", "north") + &text("quadrant", "p d° mm [m] b"), "'N 46° 00 m E'"),
        (from("359.9999", "degrees", "north") + &text("north", "DDD.D"), "'000.0'"),
        (from("300", "degrees", "north") + &text("quadrant", "P DD B"), "'North 60 West'"),
    ];
    all(&cases.iter().map(|(a, b)| (a.as_str(), *b)).collect::<Vec<_>>());
    assert_eq!(fails(&(from("['N', 5]", "degrees", "north") + &value("degrees", "north"))).kind, ErrorKind::Value);
}

#[test]
fn domains_of_subtypes_and_ranges() {
    let codes = Codes {
        domains: vec![
            Domain { field: "Pop".into(), name: "Sizes".into(), codes: vec![(crate::Value::Int(1234), "Any".into())], ..Domain::default() },
            Domain { field: "Pop".into(), subtype: Some(2), codes: vec![(crate::Value::Int(1234), "Two".into())], ..Domain::default() },
            Domain { field: "Area_km".into(), range: Some((0.0, 50.0)), ..Domain::default() },
        ],
        subtype_field: Some("Pop".into()),
        subtypes: vec![(1234, "First".into()), (2, "Second".into())],
    };
    assert_eq!(Codes::from_json(&codes.to_json()).unwrap(), codes);
    let text = |src: &str| run_with(src, Context { codes: Some(&codes), ..Context::default() }).unwrap().to_text();
    assert_eq!(text("DomainName($feature, 'Pop')"), "Any");
    assert_eq!(text("DomainName($feature, 'Pop', 1234, 'Second')"), "Two");
    assert_eq!(text("DomainName($feature, 'Pop', 1234, 2)"), "Two");
    assert_eq!(text("SubtypeName($feature)"), "First");
    let d = "var d = Domain($feature, 'Area_km'); ";
    assert_eq!(text(&format!("{d} d.type + d.min + d.max + d.dataType")), "range050esriFieldTypeDouble");
    assert_eq!(text("Domain($feature, 'Pop').name"), "Sizes");
    assert_eq!(text("Count(FilterBySubtypeCode($layer, 50))"), "1");
    let none = Codes::default();
    let v = run_with("Subtypes($feature)", Context { codes: Some(&none), ..Context::default() }).unwrap();
    assert_eq!(v, Value::Null);
}

/// Runs the examples of the file `RUSTGIS_ARCADE_EXAMPLES` names (a JSON list of name and script)
/// and prints what each gives, to be read beside what its comments say.
#[test]
#[ignore = "needs a file of scripts"]
fn examples_from_a_file_run() {
    let path = std::env::var("RUSTGIS_ARCADE_EXAMPLES").unwrap();
    let list: Vec<(String, String)> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for (name, src) in &list {
        let got = match compile(src) {
            Ok(_) => run_with(src, Context { scale: Some(5000.0), ..Context::default() }).map_or_else(|e| e.to_string(), |v| v.to_text()),
            Err(e) => format!("doesn't compile: {e}"),
        };
        println!("#### {name}\n{src}\n>>>> {got}");
    }
}

/// Compiles the scripts of the file `RUSTGIS_ARCADE_SCRIPTS` names, a JSON list of texts, and says
/// which don't compile and why.
#[test]
#[ignore = "needs a file of scripts"]
fn scripts_from_a_file_compile() {
    let path = std::env::var("RUSTGIS_ARCADE_SCRIPTS").unwrap();
    let list: Vec<String> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut why: std::collections::BTreeMap<String, usize> = Default::default();
    let mut ok = 0;
    for (i, s) in list.iter().enumerate() {
        match compile(s) {
            Ok(_) => ok += 1,
            Err(CompileError::Unsupported(names)) => names.into_iter().for_each(|n| *why.entry(format!("lacks {n}")).or_default() += 1),
            Err(e) => *why.entry(format!("#{i} {e}")).or_default() += 1,
        }
    }
    println!("{ok} of {} compile", list.len());
    why.iter().for_each(|(w, n)| println!("{n:4} {w}"));
}

/// Scripts put together at random from Arcade's words and awkward values never panic, whether they
/// compile or not. `RUSTGIS_ARCADE_RUNS` sets how many.
#[test]
fn scripts_made_at_random_never_panic() {
    let values = [
        "null",
        "true",
        "0",
        "-1",
        "2.5",
        "1e308",
        "1/0",
        "0/0",
        "-1e300",
        "''",
        "'a,é😀'",
        "'2020-01-31'",
        "'#,##0.0#;(0)%'",
        "'months'",
        "'square-miles'",
        "[]",
        "[3, 'b', null, [1]]",
        "({a: 1, 'geometry': null})",
        "$feature",
        "$feature.Pop",
        "$feature.Seen",
        "$feature['Empty']",
        "$layer",
        "Geometry($feature)",
        "Extent($feature)",
        "Date(2020, 0, 31)",
        "DateOnly(2020, 0, 1)",
        "Time(1, 2)",
        "Upper",
        "f",
        "Polyline({paths: [[[0,0],[3,4]],[]]})",
        "Polygon({rings: [[]]})",
        "Point({x: 0/0, y: 1})",
        "'Pop > 1'",
        "'{\"a\":[1]}'",
        "Polyline({paths: [[[1e308,-1e308],[-1e308,1e308]]]})",
        "4326",
        "9007199254740993",
        "-0.5",
        "'M/D/YYYY [x] h:mm:ss A Z'",
    ];
    let binary = ["+", "-", "*", "/", "%", "==", "!=", "<", ">=", "&&", "||", "&", "|", "^", "<<", ">>", ">>>", "?1:", ",", "", ")", "["];
    let functions: Vec<&str> = supported_functions().collect();
    let ds = places();
    let layers = [("$layer", Arc::new(ds.clone())), ("$map", Arc::new(ds.clone()))];
    let runs = std::env::var("RUSTGIS_ARCADE_RUNS").ok().and_then(|n| n.parse().ok()).unwrap_or(20_000);
    let mut seed = 7u64;
    let mut pick = move |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    for _ in 0..runs {
        let mut call = |inner: &str| {
            let mut args: Vec<&str> = (0..pick(5)).map(|_| values[pick(values.len())]).collect();
            if !args.is_empty() && !inner.is_empty() {
                let i = pick(args.len());
                args[i] = inner;
            }
            format!("{}({})", functions[pick(functions.len())], args.join(", "))
        };
        let (a, b) = (call(""), call(""));
        let c = call(&a);
        let mut src = format!("function f(a, b) {{ return a }} var r = {c}; r {} {b}", binary[pick(binary.len())]);
        if pick(4) == 0 {
            let at = src.char_indices().map(|c| c.0).nth(pick(src.chars().count())).unwrap_or(0);
            src.truncate(at);
        }
        let Ok(p) = compile(&src) else { continue };
        let row = Row { ds: &ds, row: pick(3) };
        let ctx =
            Context { feature: Some(&row), layers: &layers, limits: Limits { steps: 20_000, ..Limits::default() }, ..Context::default() };
        let run = std::panic::AssertUnwindSafe(|| p.eval(&ctx).map(|v| (v.to_text(), v.to_cell())));
        assert!(std::panic::catch_unwind(run).is_ok(), "{src}");
    }
}

#[test]
fn copies_and_dictionaries_that_change() {
    all(&[
        ("var a = [[1], 2]; var b = Array(a); Push(b, 3); Push(b[0], 9); [Count(a), a[0]]", "[2,[1,9]]"),
        ("var a = [[1], 2]; var b = Array(a, true); Push(b[0], 9); a[0]", "[1]"),
        ("var d = {a: 1, b: 2}; Erase(d, 'A'); Insert(d, 'c', 3); Insert(d, 'b', 4); d", r#"{"b":4,"c":3}"#),
        ("function most(x, y) { IIf(x > y, x, y) } Reduce([3, 7, 5], most)", "7"),
        ("function none(x) { var y = x } IsEmpty(none(1))", "true"),
        ("Boolean('hello')", "false"),
        ("[IsEmpty(0), IsEmpty([]), IsEmpty([], true)]", "[false,false,true]"),
    ]);
}

#[test]
fn dates_and_times_are_read_by_a_pattern() {
    all(&[
        ("DateOnly('3 Mar 2021', 'D MMM Y')", "2021-03-03"),
        ("DateOnly('Monday, March 01, 21', 'dddd, MMMM DD, YY')", "2021-03-01"),
        ("DateOnly('2021 060', 'Y DDD')", "2021-03-01"),
        ("IsEmpty(DateOnly('3 Foo 2021', 'D MMM Y'))", "true"),
        ("IsEmpty(DateOnly(2021, 12, 1))", "true"),
        ("DateOnly(86400000)", "1970-01-02"),
        ("Time('2:05 pm')", "14:05:00"),
        ("Time('12:05:09 AM')", "00:05:09"),
        ("Time('7-08', 'H-mm')", "07:08:00"),
        ("Time(3723000)", "01:02:03"),
        ("[IsEmpty(Time(90000000)), IsEmpty(Time(25, 0)), IsEmpty(Time('é9', 'hh A'))]", "[true,true,true]"),
        ("Date(DateOnly(2021, 2, 1), Time(6, 30))", "2021-03-01T06:30:00"),
        ("Date(DateOnly(2021, 2, 1), Time(6, 30), 'UTC')", "2021-03-01T06:30:00+00:00"),
        ("Date(2021, 2, 1, 6, 0, 0, 0, 'unknown')", "2021-03-01T06:00:00"),
        ("[IsNaN(Number('1.5', '0.00')), IsNaN(Number('1.555', '0.0#')), Number('1.5', '0.0#')]", "[true,true,1.5]"),
    ]);
}

#[test]
fn a_ring_outside_the_others_is_a_part() {
    all(&[
        ("Count(Polygon({rings: [[[0,0],[0,9],[9,9],[9,0],[0,0]],[[20,0],[29,0],[29,9],[20,0]]]}).rings)", "2"),
        ("Area(Polygon({rings: [[[0,0],[0,9],[9,9],[9,0],[0,0]],[[1,1],[2,1],[2,2],[1,2],[1,1]]], spatialReference: {wkid: 3857}}))", "80"),
        ("Schema(Feature(Point({x: 1, y: 2}), 'n', 5)).geometryType", "'esriGeometryPoint'"),
    ]);
}

/// Whether `got` is what a page says an example gives: a literal, words after it aside; a number to
/// the decimals it is given with.
fn as_stated(got: &Value, stated: &str) -> bool {
    let bare = |t: &str| t.chars().filter(|c| !c.is_whitespace() && !"'\"`[]{}".contains(*c)).collect::<String>().to_lowercase();
    let near = |a: &str, b: &str| {
        a == b
            || a.parse::<f64>().ok().zip(b.parse::<f64>().ok()).is_some_and(|(x, y)| {
                let decimals = b.split_once('.').map_or(0, |(_, d)| d.len() as i32);
                x == y || (decimals > 0 && (x - y).abs() <= 10f64.powi(-decimals))
            })
    };
    let text = if matches!(got, Value::Null) { "null".into() } else { bare(&got.to_text()) };
    let whole = stated.trim().trim_end_matches('.');
    let cuts =
        [Some(whole), whole.split(", for").next(), whole.split(" - ").next(), whole.split(" because").next(), whole.split(". ").next()];
    cuts.into_iter().flatten().any(|s| {
        let (a, b): (Vec<_>, Vec<_>) = (text.split(',').collect(), s.split(',').map(bare).collect());
        a.len() == b.len() && a.iter().zip(&b).all(|(a, b)| near(a, b))
    })
}

/// Runs the examples of the file `RUSTGIS_ARCADE_STATED` names and counts those that give what
/// their page says; a page's comment on a line is about the script up to it. One that uses the
/// variables of the example before it follows it.
#[test]
#[ignore = "needs a file of examples"]
fn stated_examples_give_what_they_say() {
    let path = std::env::var("RUSTGIS_ARCADE_STATED").unwrap();
    let file: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let text = |v: &serde_json::Value, k: &str| v[k].as_str().unwrap_or_default().to_string();
    let mut before: Vec<(String, String)> = Vec::new();
    let (mut right, mut all) = (0, 0);
    for e in file["examples"].as_array().unwrap() {
        let (function, code) = (text(e, "function"), text(e, "code"));
        before.retain(|(f, _)| *f == function);
        if e["checkable"].as_bool() == Some(true) {
            all += 1;
            let gives = |code: &str| {
                let run = |src: &str| compile(src).map(|_| run_with(src, Context::default()).map_err(|e| e.to_string()));
                match (run(code), before.first()) {
                    (Err(CompileError::Syntax { .. }), Some((_, first))) => run(&format!("{first}\n{code}").replace("return ", "")),
                    (r, _) => r,
                }
                .unwrap_or_else(|e| Err(format!("doesn't compile: {e}")))
            };
            let mut stated: Vec<&serde_json::Value> = e["stated"].as_array().unwrap().iter().collect();
            // What a page says of the whole script goes before its comments, which can be about a step.
            if let Some(said) = stated.iter().find(|s| s["where"] == "text" && gives(&code).is_ok_and(|v| as_stated(&v, &text(s, "value"))))
            {
                stated = vec![said];
            } else if stated.iter().any(|s| s["where"] == "comment") {
                stated.retain(|s| s["where"] == "comment");
            }
            let mut wrong = Vec::new();
            for s in stated {
                let upto = s["line"].as_u64().map_or(usize::MAX, |n| n as usize);
                let part = code.lines().take(upto).collect::<Vec<_>>().join("\n");
                let only_said = part.lines().all(|l| l.trim().is_empty() || l.trim().starts_with("//"));
                // (Up to a line within a block is no script.)
                let got = gives(if only_said || compile(&part).is_err() { &code } else { &part });
                let want = text(s, "value");
                if !got.as_ref().is_ok_and(|v| as_stated(v, &want)) {
                    wrong.push(format!("  wants {want}\n  got   {}", got.map_or_else(|e| e, |v| v.to_text())));
                }
            }
            if wrong.is_empty() {
                right += 1;
            } else {
                println!("#### {}\n{code}\n{}", text(e, "id"), wrong.join("\n"));
            }
        }
        before.push((function, code));
    }
    println!("{right} of {all} as stated");
}

#[test]
fn a_cancelled_script_stops_part_way() {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// Cancelled at the `after`th look.
    struct At(std::sync::atomic::AtomicUsize, AtomicBool);
    impl crate::progress::Probe for At {
        fn cancelled(&self) -> bool {
            if self.0.load(Ordering::Relaxed) == 0 {
                self.1.store(true, Ordering::Relaxed);
                return true;
            }
            self.0.fetch_sub(1, Ordering::Relaxed);
            false
        }
        fn begin(&self, _: u64) {}
        fn advance(&self, _: u64) {}
    }
    let long = read("var n = 0; for (var i = 0; i < 50000; i++) { n += i } n").unwrap();
    let ds = places();
    let row = Row { ds: &ds, row: 0 };
    let ctx = Context { feature: Some(&row), ..Context::default() };
    let before = steps_taken();
    assert!(long.eval(&ctx).is_ok());
    let whole = steps_taken() - before;
    for looks in [0, 1, 5] {
        let probe = Arc::new(At(looks.into(), false.into()));
        let _on = crate::progress::install(Some(probe.clone()));
        let before = steps_taken();
        assert_eq!(long.eval(&ctx).unwrap_err().kind, ErrorKind::Cancelled);
        assert!(probe.1.load(Ordering::Relaxed));
        assert!(steps_taken() - before < whole / 2, "stopped at look {looks}");
    }
}

#[test]
fn a_clause_takes_steps_by_its_length_and_runs_no_script() {
    let e = fails("Count(Filter($layer, \"arcade('1') = 1\"))");
    assert!(e.message.contains("runs a script"), "{e}");
    all(&[("Count(Filter($layer, '1 = 1'))", "3")]);
}

/// How long the costliest scripts take at the step limit, and what common ones do on a feature:
/// the numbers [`Limits::default`] gives. Run with `--ignored --nocapture`.
#[test]
#[ignore = "measures time"]
fn how_long_scripts_take() {
    let mut ds = places();
    let ring: Vec<Coord> = (0..=2000)
        .map(|i| (f64::from(i % 2000) * std::f64::consts::TAU / 2000.0).sin_cos())
        .map(|(y, x)| Coord::new(500_000.0 + 1000.0 * x, 5_000_000.0 + 1000.0 * y))
        .collect();
    ds.features.edit_rows(|rows| rows.iter_mut().for_each(|f| f.geometry = Some(Geometry::Polygon(vec![vec![ring.clone()]]))));
    let layers = [("$layer", Arc::new(ds.clone())), ("$map", Arc::new(ds.clone()))];
    let fields = ds.fields.iter().map(|f| f.name.clone()).collect::<Vec<_>>();
    println!("{fields:?}");
    let forever = |body: &str| format!("var x = 0; var a = [3, 1, 2]; var t = 'abcdefghij'; for (var i = 0; true; i++) {{ {body} }}");
    let scripts = [
        ("adds", forever("x += i")),
        ("texts", forever("t = Text(i, '#,##0.00')")),
        ("replaces", forever("x = Replace('abcabcabcabcabc', 'b', 'xyz')")),
        ("sorts", forever("Sort(a)")),
        ("dates", forever("x = Text(DateAdd(Now(), i, 'days'), 'dddd D MMM Y')")),
        ("areas", forever("x = AreaGeodetic($feature)")),
        ("buffers", forever("x = Buffer($feature, 10)")),
        ("intersects", forever("x = Intersection($feature, Buffer($feature, -10))")),
        ("distances", forever("x = Distance($feature, Centroid($feature))")),
        ("tables", forever("x = Count(Filter($layer, '1 = 1'))")),
        ("json", forever("x = FromJSON('{\"a\":[1,2,3],\"b\":{\"c\":1}}')")),
        ("one field in words", "Upper($feature.Name) + ' (' + Text($feature.Pop, '#,###') + ')'".into()),
        ("classes", "var p = $feature.Pop; When(p > 100, 'big', p > 10, 'mid', 'small')".into()),
        ("lines", "var out = []; if (!IsEmpty($feature.Name)) { Push(out, $feature.Name) } if ($feature.Pop > 5) { Push(out, 'x') } Concatenate(out, TextFormatting.NewLine)".into()),
    ];
    for (what, script) in scripts {
        let program = match read(&script) {
            Ok(p) => p,
            Err(e) => {
                println!("{what}: {e}");
                continue;
            }
        };
        let row = Row { ds: &ds, row: 0 };
        let ctx = Context { feature: Some(&row), layers: &layers, ..Context::default() };
        let (t0, before) = (std::time::Instant::now(), steps_taken());
        let mut runs = 0u32;
        let mut end = String::new();
        while runs == 0 || (runs < 20_000 && t0.elapsed().as_millis() < 300) {
            end = program.eval(&ctx).map_or_else(|e| e.to_string(), |v| v.to_text());
            runs += 1;
        }
        println!("{what}: {:?} a run, {} steps, {end}", t0.elapsed() / runs, (steps_taken() - before) / u64::from(runs));
    }
}
