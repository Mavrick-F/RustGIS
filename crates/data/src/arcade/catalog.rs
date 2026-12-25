//! Every function Esri's Arcade reference documents: those this interpreter runs, with how many
//! arguments they take, and those it knows but doesn't have ([`UNSUPPORTED`]), so that a script
//! calling one is refused by name rather than read as a mistake or answered with a wrong value.

/// No limit but the parser's on the arguments.
const ANY: usize = usize::MAX;

macro_rules! functions {
    ($($variant:ident $name:literal $min:literal $max:expr;)*) => {
        /// A function this interpreter runs.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(super) enum F { $($variant,)* }

        /// Name, function, fewest and most arguments.
        const FUNCTIONS: &[(&str, F, usize, usize)] = &[$(($name, F::$variant, $min, $max),)*];
    };
}

functions! {
    // Text.
    Concatenate "Concatenate" 1 ANY;
    Find "Find" 2 3;
    FromCharCode "FromCharCode" 1 ANY;
    FromCodePoint "FromCodePoint" 1 ANY;
    Guid "Guid" 0 1;
    Left "Left" 2 2;
    Lower "Lower" 1 1;
    Mid "Mid" 2 3;
    Proper "Proper" 1 2;
    Replace "Replace" 3 4;
    Right "Right" 2 2;
    Split "Split" 2 4;
    StandardizeFilename "StandardizeFilename" 1 1;
    StandardizeGuid "StandardizeGuid" 2 2;
    Text "Text" 1 2;
    ToCharCode "ToCharCode" 1 2;
    ToCodePoint "ToCodePoint" 1 2;
    ToHex "ToHex" 1 1;
    Trim "Trim" 1 1;
    Upper "Upper" 1 1;
    UrlEncode "UrlEncode" 1 1;
    // Math.
    Abs "Abs" 1 1;
    Acos "Acos" 1 1;
    Asin "Asin" 1 1;
    Atan "Atan" 1 1;
    Atan2 "Atan2" 2 2;
    Average "Average" 0 ANY;
    Ceil "Ceil" 1 2;
    Constrain "Constrain" 3 3;
    Cos "Cos" 1 1;
    Exp "Exp" 1 1;
    Floor "Floor" 1 2;
    Log "Log" 1 2;
    Max "Max" 0 ANY;
    Mean "Mean" 0 ANY;
    Min "Min" 0 ANY;
    Number "Number" 1 2;
    Pow "Pow" 2 2;
    Product "Product" 0 ANY;
    Random "Random" 0 0;
    Round "Round" 1 2;
    Sin "Sin" 1 1;
    Sqrt "Sqrt" 1 1;
    Stdev "Stdev" 0 ANY;
    Sign "Sign" 1 1;
    Sum "Sum" 0 ANY;
    Tan "Tan" 1 1;
    Variance "Variance" 0 ANY;
    // Logical.
    Boolean "Boolean" 1 1;
    Decode "Decode" 2 ANY;
    DefaultValue "DefaultValue" 2 3;
    Equals "Equals" 2 2;
    Iif "IIf" 3 3;
    IsEmpty "IsEmpty" 1 2;
    IsNan "IsNan" 1 1;
    TypeOf "TypeOf" 1 1;
    When "When" 3 ANY;
    // Dates.
    ChangeTimeZone "ChangeTimeZone" 2 2;
    Date "Date" 0 8;
    DateAdd "DateAdd" 2 3;
    DateDiff "DateDiff" 2 4;
    DateOnly "DateOnly" 0 3;
    Day "Day" 1 1;
    Hour "Hour" 1 1;
    IsoMonth "ISOMonth" 1 1;
    IsoWeek "ISOWeek" 1 1;
    IsoWeekday "ISOWeekday" 1 1;
    IsoYear "ISOYear" 1 1;
    Millisecond "Millisecond" 1 1;
    Minute "Minute" 1 1;
    Month "Month" 1 1;
    Now "Now" 0 0;
    Second "Second" 1 1;
    Time "Time" 0 4;
    TimeZone "TimeZone" 1 1;
    TimeZoneOffset "TimeZoneOffset" 1 1;
    Timestamp "Timestamp" 0 0;
    Today "Today" 0 0;
    ToUtc "ToUTC" 1 1;
    Week "Week" 1 2;
    Weekday "Weekday" 1 1;
    Year "Year" 1 1;
    // Arrays and dictionaries.
    All "All" 2 2;
    Any "Any" 2 2;
    Array "Array" 0 2;
    Back "Back" 1 1;
    Count "Count" 1 1;
    Dictionary "Dictionary" 0 ANY;
    Distinct "Distinct" 0 ANY;
    Erase "Erase" 2 2;
    Filter "Filter" 2 2;
    First "First" 1 1;
    FromJson "FromJSON" 1 1;
    Front "Front" 1 1;
    GetKeys "GetKeys" 1 1;
    GetValues "GetValues" 1 1;
    HasKey "HasKey" 2 2;
    HasValue "HasValue" 2 2;
    Includes "Includes" 2 2;
    IndexOf "IndexOf" 2 2;
    Insert "Insert" 3 3;
    Map "Map" 2 2;
    None "None" 2 2;
    Pop "Pop" 1 1;
    Push "Push" 2 2;
    Reduce "Reduce" 2 3;
    Resize "Resize" 2 3;
    Reverse "Reverse" 1 1;
    Slice "Slice" 1 3;
    Sort "Sort" 1 2;
    Splice "Splice" 0 ANY;
    Top "Top" 2 2;
    // Features and feature sets.
    Console "Console" 0 ANY;
    Domain "Domain" 2 3;
    DomainCode "DomainCode" 2 4;
    DomainName "DomainName" 2 4;
    Expects "Expects" 1 ANY;
    Feature "Feature" 1 ANY;
    FeatureInFilter "FeatureInFilter" 2 2;
    FeatureSet "FeatureSet" 1 2;
    FeatureSetByName "FeatureSetByName" 2 4;
    FilterBySubtypeCode "FilterBySubtypeCode" 2 2;
    GroupBy "GroupBy" 3 3;
    OrderBy "OrderBy" 2 2;
    Schema "Schema" 1 1;
    GdbVersion "GdbVersion" 1 1;
    TimeReceived "TimeReceived" 1 1;
    SubtypeCode "SubtypeCode" 1 1;
    SubtypeName "SubtypeName" 1 1;
    Subtypes "Subtypes" 1 1;
    // Geometry.
    Angle "Angle" 2 3;
    Area "Area" 1 2;
    AreaGeodetic "AreaGeodetic" 1 3;
    Bearing "Bearing" 2 3;
    Buffer "Buffer" 2 3;
    Centroid "Centroid" 1 2;
    Clip "Clip" 2 2;
    Contains "Contains" 2 2;
    ConvertDirection "ConvertDirection" 3 3;
    ConvexHull "ConvexHull" 1 1;
    Crosses "Crosses" 2 2;
    Densify "Densify" 2 3;
    Difference "Difference" 2 2;
    Disjoint "Disjoint" 2 2;
    Distance "Distance" 2 3;
    DistanceGeodetic "DistanceGeodetic" 2 4;
    DistanceToCoordinate "DistanceToCoordinate" 2 2;
    EnvelopeIntersects "EnvelopeIntersects" 2 2;
    Extent "Extent" 1 1;
    Generalize "Generalize" 2 4;
    Geometry "Geometry" 1 1;
    Intersection "Intersection" 2 2;
    Intersects "Intersects" 2 2;
    LabelPoint "LabelPoint" 1 1;
    Length "Length" 1 2;
    LengthGeodetic "LengthGeodetic" 1 3;
    MultiPartToSinglePart "MultiPartToSinglePart" 1 1;
    Multipoint "Multipoint" 1 1;
    NearestCoordinate "NearestCoordinate" 2 2;
    NearestVertex "NearestVertex" 2 2;
    Overlaps "Overlaps" 2 2;
    Point "Point" 1 1;
    PointToCoordinate "PointToCoordinate" 2 2;
    Polygon "Polygon" 1 1;
    Polyline "Polyline" 1 1;
    Relate "Relate" 3 3;
    RingIsClockwise "RingIsClockwise" 1 1;
    Rotate "Rotate" 2 3;
    SetGeometry "SetGeometry" 2 2;
    SymmetricDifference "SymmetricDifference" 2 2;
    Touches "Touches" 2 2;
    Union "Union" 1 ANY;
    Within "Within" 2 2;
}

/// Documented functions that aren't here: they ask a portal, a geodatabase, a knowledge graph or a
/// track for something no map file holds, need Z or M values, which RustGIS doesn't keep, or need
/// geometry work RustGIS's own doesn't match.
pub(super) const UNSUPPORTED: &[&str] = &[
    "Attachments",
    "BufferGeodetic",
    "Cut",
    "DensifyGeodetic",
    "FeatureSetByAssociation",
    "FeatureSetById",
    "FeatureSetByPortalItem",
    "FeatureSetByRelationshipClass",
    "FeatureSetByRelationshipName",
    "GetEnvironment",
    "GetFeatureSet",
    "GetFeatureSetInfo",
    "GetGroups",
    "GetUser",
    "Hash",
    "IsSelfIntersecting",
    "IsSimple",
    "KnowledgeGraphByPortalItem",
    "Length3D",
    "MeasureToCoordinate",
    "NextSequenceValue",
    "Offset",
    "ParseDate",
    "Portal",
    "QueryGraph",
    "Simplify",
    "ToLocal",
    "TrackAccelerationAt",
    "TrackAccelerationWindow",
    "TrackCurrentAcceleration",
    "TrackCurrentDistance",
    "TrackCurrentSpeed",
    "TrackCurrentTime",
    "TrackDistanceAt",
    "TrackDistanceWindow",
    "TrackDuration",
    "TrackFieldWindow",
    "TrackGeometryWindow",
    "TrackIndex",
    "TrackSpeedAt",
    "TrackSpeedWindow",
    "TrackStartTime",
    "TrackWindow",
];

/// The profile variables Arcade documents, but `$feature` and `$view`: their values come from the
/// caller ([`super::Context::globals`], [`super::Context::layers`]).
pub(super) const GLOBALS: &[&str] = &[
    "aggregatedfeatures",
    "analysis",
    "datapoint",
    "datastore",
    "editcontext",
    "featureset",
    "graph",
    "layer",
    "locationupdates",
    "map",
    "measure",
    "originaldatastore",
    "originalfeature",
    "previousvalue",
    "reclass",
    "target",
    "value",
    "voxel",
];

/// The function called `name`, in any letter case, with its fewest and most arguments.
pub(super) fn function(name: &str) -> Option<(&'static str, F, usize, usize)> {
    FUNCTIONS.iter().find(|f| f.0.eq_ignore_ascii_case(name)).copied()
}

/// The documented function called `name` that isn't supported, as Esri writes it.
pub(super) fn unsupported(name: &str) -> Option<&'static str> {
    UNSUPPORTED.iter().find(|f| f.eq_ignore_ascii_case(name)).copied()
}

/// The names of the functions this interpreter runs, as Esri writes them.
pub fn supported_functions() -> impl Iterator<Item = &'static str> {
    FUNCTIONS.iter().map(|f| f.0)
}

/// The names of the documented functions it doesn't have.
pub fn unsupported_functions() -> impl Iterator<Item = &'static str> {
    UNSUPPORTED.iter().copied()
}

/// The closest supported names to `name`, for an error about an unknown function.
pub(super) fn closest(name: &str) -> String {
    let ids = crate::suggest::closest(name, FUNCTIONS.iter().map(|f| (f.0, "")), crate::suggest::MAX);
    crate::suggest::did_you_mean(&ids, "")
}

impl F {
    /// As Esri writes it.
    pub(super) fn name(self) -> &'static str {
        FUNCTIONS.iter().find(|f| f.1 == self).map_or("", |f| f.0)
    }

    /// Whether it reads nothing of a feature given to it but its shape.
    pub(super) fn reads_only_shape(self) -> bool {
        matches!(
            self,
            F::Angle
                | F::Area
                | F::AreaGeodetic
                | F::Bearing
                | F::Buffer
                | F::Centroid
                | F::Clip
                | F::Contains
                | F::ConvexHull
                | F::Crosses
                | F::Densify
                | F::Difference
                | F::Disjoint
                | F::Distance
                | F::DistanceGeodetic
                | F::DistanceToCoordinate
                | F::EnvelopeIntersects
                | F::Extent
                | F::Generalize
                | F::Geometry
                | F::Intersection
                | F::Intersects
                | F::LabelPoint
                | F::Length
                | F::LengthGeodetic
                | F::MultiPartToSinglePart
                | F::NearestCoordinate
                | F::NearestVertex
                | F::Overlaps
                | F::PointToCoordinate
                | F::Relate
                | F::Rotate
                | F::SymmetricDifference
                | F::Touches
                | F::Union
                | F::Within
        )
    }

    /// Whether it reads the coded values or subtypes of the feature's layer ([`super::Codes`]).
    pub(super) fn reads_codes(self) -> bool {
        matches!(self, F::Domain | F::DomainCode | F::DomainName | F::SubtypeCode | F::SubtypeName | F::Subtypes | F::FilterBySubtypeCode)
    }

    /// Whether what it gives depends on the time it runs.
    pub(super) fn reads_clock(self, args: usize) -> bool {
        matches!(self, F::Now | F::Today | F::Timestamp) || matches!(self, F::Date | F::DateOnly | F::Time) && args == 0
    }
}
