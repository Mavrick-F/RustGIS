// Arcade scripts to damage, for `hostile_tests` and the `arcade` fuzz target.
&[
    "$feature.name + TextFormatting.NewLine + Text($feature.n, '#,###.0')",
    "var n = $feature['n'];\nif (IsEmpty(n)) { return 'none'; }\nreturn When(n > 1, 'high', n > 0, `${n} low`, 'under');",
    "function f(a) { return a * 2 }\nvar t = 0; for (var i in [1, 2, 3]) { t += f(i) }\nreturn Round(t / 7, 2)",
    "Text(DateAdd($feature.d, 3, 'days'), 'MMM D, Y')",
    "IIf(Area($feature, 'acres') > 3, Upper($feature.name), Decode($feature.n, 1, 'a', 'b'))",
]
