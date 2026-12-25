//! The plain properties of the types the readers read that no reader looks at. Each is either lost
//! ([`LOST`]: the closing walk, [`super::coverage`], notes a value that isn't a usual one) or changes
//! nothing on a flat map ([`QUIET`], with why). A property that holds an object of the
//! specification needs no row: the walk meets the object itself. `spec_tests` checks that every
//! property of every read type is named by a reader, in [`super::enums`], or here.

use std::collections::HashMap;
use std::sync::OnceLock;

use rustgis_data::loss::LossCode::{self, *};
use serde_json::Value;

/// Properties that change what is shown.
#[derive(Clone, Copy, Debug)]
pub struct Lost {
    /// Their names (between spaces).
    pub names: &'static str,
    /// The only types it is said of; empty for every type that has them.
    of: &'static str,
    /// The values (between spaces, as [`said`] writes them) that ask for nothing of their own.
    usual: &'static str,
    code: LossCode,
    text: &'static str,
}

const fn l(names: &'static str, usual: &'static str, code: LossCode, text: &'static str) -> Lost {
    Lost { names, of: "", usual, code, text }
}

const fn of(types: &'static str, names: &'static str, usual: &'static str, code: LossCode, text: &'static str) -> Lost {
    Lost { names, of: types, usual, code, text }
}

const LEGEND: &str = "a legend's own spacing, columns and choice of parts, laid out as RustGIS does";
const BAR: &str = "finer settings of a scale bar";
const GRID: &str = "finer settings of a map grid's labels and ticks";
const CALLOUT: &str = "the finer shape of a callout";
const ALONG: &str = "finer rules of where markers go along a line";
const EXTENT: &str = "the finer look of an extent indicator";
const TABLE: &str = "a table frame's own spacing and rows";
const INDENT: &str = "indents of text";
const HEAT: &str = "a heat map's own range of densities";
const HILLSHADE: &str = "a hillshade's own heights";
const MOSAIC: &str = "a mosaic's chosen variables, ranges or footprints";
const POPUP: &str = "pop-up parts across several columns or rows";
const PROFILE: &str = "colors in a color profile of their own";
const SERIES: &str = "a map series' own numbers, order or rounded scales";
const TRACKS: &str = "tracks and earlier observations of moving features";
const CONTENTS: &str = "legend entries shown only while their features are in view, always shown";
const SCALES: &str = "symbols or layout elements shown only between scales, always shown";

#[rustfmt::skip]
pub const LOST: &[Lost] = &[
    // Labels.
    l("labelPriority", "-1 0", ApproximatedArcgisLabel, "which labels are placed first"),
    l("polygonBoundaryWeight", "0 200", ApproximatedArcgisLabel, "how strongly labels keep off a polygon's boundary"),
    l("contourMaximumAngle", "0 90", ApproximatedArcgisLabel, "the steepest a contour's label goes"),
    l("maximumNumberOfLines minimumNumberOfCharsPerLine", "0 3", ApproximatedArcgisLabel, "how many lines a stacked label takes and how short they are"),
    l("labelLargestPolygon", "true", ApproximatedArcgisLabel, "labels on every polygon of a feature, not its largest alone"),
    l("enableConnection", "true", ApproximatedArcgisLabel, "lines that meet, each labeled on its own"),
    l("removeExtraWhiteSpace", "true", ApproximatedArcgisLabel, "extra spaces kept in labels"),
    l("removeExtraLineBreaks", "false", ApproximatedArcgisLabel, "extra line breaks taken out of labels"),
    l("avoidPolygonHoles", "true", ApproximatedArcgisLabel, "labels that may lie over the holes of polygons"),
    l("canRemoveOverlappingLabel", "true", ApproximatedArcgisLabel, "labels kept though they overlap"),
    l("measureFromClippedFeatureGeometry", "true", ApproximatedArcgisLabel, "label offsets measured from a whole feature, not its part in view"),
    l("useLineDirection", "true", ApproximatedArcgisLabel, "places along a line counted whichever way it goes"),
    l("trimStackingSeparators", "true", ApproximatedArcgisLabel, "separators kept at the ends of a stacked label's lines"),
    l("splitAfter", "true", ApproximatedArcgisLabel, "labels split before a separator, not after it"),
    l("splitForced", "false", ApproximatedArcgisLabel, "labels split at every separator"),
    of("CIMMaplexStackingSeparator", "separator", ",", ApproximatedArcgisLabel, "the characters a label may be split at"),
    l("aboveStart aboveAlong aboveEnd belowStart belowAlong belowEnd centerStart centerAlong centerEnd \
       aboveBefore aboveAfter belowBefore belowAfter centerBefore centerAfter", "0 3", ApproximatedArcgisLabel, "which places beside a line labels try first"),
    l("onTop", "false", ApproximatedArcgisLabel, "labels set on their line"),
    l("stacking", "0 1", ApproximatedArcgisLabel, "the order labels are stacked, shrunk, shortened or run over to fit"),
    l("overrun", "0 2", ApproximatedArcgisLabel, "the order labels are stacked, shrunk, shortened or run over to fit"),
    l("fontCompression", "0 3", ApproximatedArcgisLabel, "the order labels are stacked, shrunk, shortened or run over to fit"),
    l("fontReduction", "0 4", ApproximatedArcgisLabel, "the order labels are stacked, shrunk, shortened or run over to fit"),
    of("CIMMaplexStrategyPriorities", "abbreviation", "0 5", ApproximatedArcgisLabel, "the order labels are stacked, shrunk, shortened or run over to fit"),
    l("isMinimumSizeBasedOnArea", "false", ApproximatedArcgisLabel, "features left unlabeled by their area, not their length"),
    l("boundaryLabelingAllowHoles boundaryLabelingAllowSingleSided boundaryLabelingSingleSidedOnLine", "false", ApproximatedArcgisLabel, "labels along polygons' boundaries on one side or in holes"),
    l("isOffsetFromFeatureGeometry useExactSymbolOutline", "false", ApproximatedArcgisLabel, "label offsets measured from a feature's exact shape or symbol"),
    l("allowAsymmetricOverrun", "false", ApproximatedArcgisLabel, "labels that run over one side of their feature"),
    l("isLabelBufferHardConstraint", "false", ApproximatedArcgisLabel, "the space around labels always kept"),
    l("preferLabelNearMapBorder", "false", ApproximatedArcgisLabel, "line labels near the map's border"),
    l("preferLabelNearJunction", "false", ApproximatedArcgisLabel, "line labels near junctions"),
    l("avoidOverlappingLabeledPolygonsAsIfHoles", "false", ApproximatedArcgisLabel, "labels that keep off other labeled polygons"),
    l("alignLabelToLineDirection", "false", ApproximatedArcgisLabel, "labels that follow their line's direction, upside down where it turns back"),
    l("alignLabelToAngle", "false", ApproximatedArcgisLabel, "places of labels turned with their field's angle"),
    l("allowStraddleStacking", "false", ApproximatedArcgisLabel, "stacked labels with their line between them"),
    l("canFlipStackedStreetLabel canPlaceLabelOnTopOfFeature canReduceLeading", "false", ApproximatedArcgisLabel, "the ways a street's label is fitted"),
    l("enableSecondaryOffset", "false", ApproximatedArcgisLabel, "a second distance labels try from their feature"),
    l("placeOnlyInsidePolygon", "false", ApproximatedArcgisLabel, "polygons too small for their label, labeled anyway"),
    l("maximumCharacterSpacing maximumWordSpacing", "0 100 150 200", ApproximatedArcgisLabel, "labels spread out along their feature by a limit of its own"),
    l("minimumEndOfStreetClearance preferredEndOfStreetClearance", "0", ApproximatedArcgisLabel, "the space between a street's label and its end"),
    l("polygonAnchorPointPerimeterInset", "0", ApproximatedArcgisLabel, "how far inside a polygon its label's leader line ends"),
    l("maxDistanceFromTarget", "0", ApproximatedArcgisLabel, "the farthest a label goes from its feature"),
    of("CIMMaplexOffsetAlongLineProperties", "distance tolerance", "0", ApproximatedArcgisLabel, "how far along a line its label is"),
    // Text.
    l("wordSpacing", "0 100", DroppedArcgisSymbol, "the space between words of text"),
    l("indentBefore indentAfter indentFirstLine", "0", DroppedArcgisSymbol, INDENT),
    l("glyphRotation", "0", DroppedArcgisSymbol, "letters turned by themselves"),
    l("useDartSymbol useFixedDartWidth snapLeaderToCornersOnly", "false", ApproximatedArcgisSymbol, CALLOUT),
    l("leaderLinePercentage leaderOffset", "0 70 100", ApproximatedArcgisSymbol, CALLOUT),
    of("CIMBackgroundCallout CIMPointSymbolCallout", "gap", "0", ApproximatedArcgisSymbol, CALLOUT),
    of("CIMLineCallout CIMSimpleLineCallout", "gap", "0 5", ApproximatedArcgisSymbol, CALLOUT),
    // Symbols and how layers show them.
    l("skipMarkerRate maxRandomOffset numberOfSizes minZoom maxZoom customEndingOffset", "0 1", ApproximatedArcgisSymbol, ALONG),
    l("placeAtExtremities placeOnControlPoints keepUpright", "false", ApproximatedArcgisSymbol, ALONG),
    of("CIMMarkerPlacementInsidePolygon", "randomness", "0 100", ApproximatedArcgisSymbol, "how random a polygon's markers are placed"),
    l("CMYKColorProfile RGBColorProfile", "", ApproximatedArcgisSymbol, PROFILE),
    l("layerMasks", "", DroppedArcgisSymbol, "masks of other layers"),
    of("CIMMap", "useMasking", "true", DroppedArcgisSymbol, "masks turned off for the whole map"),
    of("CIMSymbolReference", "minScale maxScale", "0 NaN", DroppedArcgisSymbol, SCALES),
    // Renderers.
    l("useExclusionSymbol", "false", DroppedArcgisRenderer, "features left out of the classes by an exclusion"),
    l("flanneryCompensation", "false", ApproximatedArcgisRenderer, "circles enlarged for how they are seen (Flannery)"),
    l("sizeValues", "", ApproximatedArcgisRenderer, "sizes at values in between, drawn straight from the smallest to the largest"),
    l("maxPixelIntensityReferenceScale searchRadius", "0", ApproximatedArcgisRenderer, HEAT),
    l("minLabel maxLabel", "", DroppedArcgisRenderer, "a heat map's labels in the legend"),
    // Rasters.
    of("CIMRasterColorMapColorizer", "bandID", "-1 0", DroppedArcgisRenderer, "a color map of a band but the first"),
    l("hillshadeZFactor", "0 1", ApproximatedArcgisRenderer, HILLSHADE),
    l("ZOffset constantZ", "0", ApproximatedArcgisRenderer, HILLSHADE),
    l("geoid", "false", ApproximatedArcgisRenderer, HILLSHADE),
    l("useDefaultColor", "false", DroppedArcgisRenderer, "the color of a raster's values in no class"),
    l("activeCustomColorizer", "", DroppedArcgisRenderer, "an image service's colorizer of its own"),
    l("activeRangeName activeVariables", "", DroppedArcgisRenderer, MOSAIC),
    l("drawFootprints", "false", DroppedArcgisRenderer, MOSAIC),
    // Layers and maps.
    l("showPreviousObservations showTracks", "false", DroppedArcgisLayer, TRACKS),
    l("exclusionSet", "", DroppedArcgisLayer, "features left out one by one"),
    l("useVisibilityTimeExtent", "false", DroppedArcgisLayer, "layers shown only within a time of their own"),
    l("currentStyle", "", DroppedArcgisLayer, "the chosen one of a vector tile layer's styles"),
    of("CIMFeatureLayer CIMRasterLayer CIMVectorTileLayer CIMTiledServiceLayer CIMImageServiceLayer CIMWMSLayer CIMMapImageLayer CIMDynamicServiceLayer \
        CIMMosaicLayer CIMGroupLayer", "refreshRate", "-1 0", DroppedArcgisSetting, "layers that refresh themselves"),
    l("hotlinkField", "", DroppedArcgisPopup, "links that open from a field"),
    l("selectable", "true", DroppedArcgisSetting, "layers whose features can't be selected"),
    l("showLegends", "true", ApproximatedArcgisElement, LEGEND),
    l("layersExcludedFromClipping", "", DroppedArcgisSetting, "layers left out of the map's clip"),
    l("clipToFullExtent", "false", DroppedArcgisSetting, "a clip to the map's full extent"),
    l("mapParameters capabilitiesParameters", "", DroppedArcgisSetting, "what a web service is asked for besides"),
    // Layouts.
    l("groupGap textGap horizontalPatchGap verticalPatchGap verticalItemGap", "0 5", ApproximatedArcgisElement, LEGEND),
    l("showDescription makeColumnsSameWidth", "true", ApproximatedArcgisElement, LEGEND),
    l("classIndent headingIndent layerNameIndent", "0", ApproximatedArcgisElement, LEGEND),
    l("scaleToPatch keepTogether useMapSeriesShape", "false", ApproximatedArcgisElement, LEGEND),
    l("groupFilter", "", ApproximatedArcgisElement, LEGEND),
    of("CIMLegend", "autoFonts balanceColumns", "true", ApproximatedArcgisElement, LEGEND),
    of("CIMHorizontalLegendItem CIMVerticalLegendItem CIMNestedLegendItem CIMHorizontalBarLegendItem", "autoVisibility", "false", ApproximatedArcgisElement, CONTENTS),
    l("labelEnds leaderOverhang", "false 0", ApproximatedArcgisElement, LEGEND),
    of("CIMNestedLegendItem", "showOutlines autoLayout", "true", ApproximatedArcgisElement, LEGEND),
    of("CIMNestedLegendItem CIMHorizontalBarLegendItem", "lineLength", "0", ApproximatedArcgisElement, LEGEND),
    l("displayFirstOutside displayLastOutside useFractionCharacters stepped alignToZeroPoint computeAtCenter", "false", ApproximatedArcgisElement, BAR),
    l("calibrationAngle", "0", DroppedArcgisElement, "the calibration of a north arrow"),
    of("CIMScaleLine CIMDoubleFillScaleBar CIMSingleFillScaleBar CIMLegend CIMMarkerNorthArrow CIMMapFrame CIMTableFrame CIMGroupElement CIMGraphicElement",
       "minScale maxScale", "0 NaN", DroppedArcgisElement, SCALES),
    l("visibleIndices edgeAffinity", "", ApproximatedArcgisElement, GRID),
    l("drawCornerLabelsInside drawPerpendicular clipUTMZone", "false", ApproximatedArcgisElement, GRID),
    l("lineSelection", "0 7", ApproximatedArcgisElement, GRID),
    l("useMapBackgroundColor", "true", ApproximatedArcgisElement, "a map frame without its map's background"),
    l("collapseSize", "0 4", ApproximatedArcgisElement, EXTENT),
    l("symbolizeExterior", "false", ApproximatedArcgisElement, EXTENT),
    l("shadowCornerRounding", "0", ApproximatedArcgisElement, "rounded corners of a frame's shadow"),
    l("fieldGap rowGap horizontalTextGap verticalTextGap rowLimit alternate1RowBackgroundCount alternate2RowBackgroundCount", "0 1", ApproximatedArcgisElement, TABLE),
    of("CIMTableFrame", "columnGap", "0 5", ApproximatedArcgisElement, TABLE),
    of("CIMGraticule CIMMeasuredGrid", "customOrigin", "", ApproximatedArcgisElement, GRID),
    of("CIMGridPattern", "gap", "0", ApproximatedArcgisElement, GRID),
    l("referenceLocation", "", DroppedArcgisElement, "the place a north arrow is worked out at"),
    of("CIMTableFrameField", "enableWordWrapping group", "false", ApproximatedArcgisElement, TABLE),
    of("CIMTableFrameField", "displayName", "", ApproximatedArcgisElement, "the headings of a table frame's fields"),
    of("CIMNumericFormat CIMPercentageFormat", "suffix", "", ApproximatedArcgisElement, "text after a number"),
    l("startingPageNumber scaleRounding", "0 1 1000", ApproximatedArcgisElement, SERIES),
    l("sortAscending", "true", ApproximatedArcgisElement, SERIES),
    l("numberField categoryField", "", ApproximatedArcgisElement, SERIES),
    l("syncRotation", "false", ApproximatedArcgisElement, "a map frame turned with another's view"),
    // Pop-ups.
    l("columnSpan rowSpan", "0 1", DroppedArcgisPopup, POPUP),
    l("fieldsFontInfo", "", DroppedArcgisPopup, "the font of a pop-up's fields"),
    l("popupHtmlText", "", DroppedArcgisPopup, "pop-ups of drawn graphics"),
];

/// The properties that change nothing on a flat map, by why (between spaces; `CIMType.property` for one
/// type's).
#[cfg(test)]
#[rustfmt::skip]
pub const QUIET: &[(&str, &str)] = &[
    ("Only a scene shows it, and a scene is noted as a whole.",
     "depth3D height3D closeCaps3D verticalOrientation3D offsetZ angleX angleY invertBackfaceTexture normalToSurface minDistance maxDistance \
      allowDrapingOnIntegratedMesh isFlattened featureElevationExpression customElevationSurfaceLayers groundElevationSurfaceLayer \
      surfacesExcludedFromClipping defaultGlobeTransparency nearPlaneClipDistance defaultFieldOfView fieldOfView enableNavigationBelowGround \
      verticalExaggerationScaleFactor viewportHeight viewportWidth roll z ZFieldName animationActiveTrackName elevationDisplayUnit"),
    ("It only works with a switch that is read or noted itself.",
     "secondaryOffset secondaryOffsetMinimum secondaryOffsetMaximum fontHeightReductionStep fontWidthReductionLimit fontWidthReductionStep \
      truncationMinimumLength truncationPreferredCharacters truncationExcludedCharacters truncationMarkerCharacter keyNumberGroupName \
      preferLabelNearJunctionClearance preferLabelNearMapBorderClearance invertedLabelTolerance alignmentWidth fixedDartWidth dartWidth \
      exclusionLabel exclusionDescription previousObservationsCount backgroundValueRed backgroundValueGreen \
      backgroundValueBlue ESRIStretchContrast ESRIStretchContrastR ESRIStretchContrastG ESRIStretchContrastB ESRIStretchMean \
      ESRIStretchMeanR ESRIStretchMeanG ESRIStretchMeanB useCustomMinMax randomMin randomMax dataValues transparencyValues useClassBreaks \
      customClippingShapeURI intersectLayerPath mapFrameLinkName foreignKey primaryKey joinForward oneToFirst propertyName midpointMarkHeight \
      descriptionWidth labelWidth countPrefix countSuffix featureCountPrefix featureCountSuffix manualColumn useCameraEffect useVisualEffect \
      marginUnits valueUnits zeroPoint CIMParagraphTextGraphic.columnGap CIMTableFrame.balanceColumns"),
    ("The type is noted whole.",
     "dotSize dotValue randomSeed maintainDensity maskingLayer excludeDotsFromMaskedArea fixedPlacement symbolLabel CIMDotDensityRenderer.useMasking \
      dictionaryName fieldNames fieldLabels fieldTotals showSizeLegend sizeLegendHeading preventChartOverlap drawChartSymbolsAboveAllLayers \
      relationshipName displayCount filterByMaxLinks filterByMinLinks maxLinks minLinks graphMLURI notesURI interactiveLayoutMode object featureEffects layerEffects \
      removeEdgeEffect boundaryLayer footprintLayer imageLayer seamlineLayer definitionExpressionName"),
    ("RustGIS draws it its one way, a hair apart from ArcGIS's.",
     "ligatures kerning drawSoftHyphen extrapolateBaselines compatibilityMode flipAngle drawGlyphsAsGeometry leaderTolerance autoSnap \
      placePerPart barWidth angleAbove angleBelow edgeMinimumLength maxInteriorAngle useMapClipShape drawLabelsParallel start stop geographicCoordinateSystem \
      maxPixelIntensity autoAdjustPixelIntensity pixelIntensityStops rendererQuality includeMaximumInScaleRanges enableWraparound \
      maxDataValue legendSymbolCount lookup redLookup greenLookup blueLookup lumLookup useAdvancedLabeling useDefaultMapping \
      isDefaultLabelVisible CIMTableMediaInfo.fieldsFont"),
    ("How the author made or edits it, or ArcGIS's own keeping.",
     "sampleSize autoGenerateFeatureTemplates alwaysUpdateClassLabels showClassGaps showClassVisibility criticalBreak editable styleGallery \
      minimumLabel defaultDescription colorLocked primitiveName thumbnailURI symbolName stylePath bookID isReferencedColor overprint \
      simulateOverprint countryISO languageISO expressionTitle ID snappable searchable showMapTips useSelectionSymbol rasterizeOnExport \
      enableLayerEffects tags toolFilter toolProgID defaultToolGUID excludedToolGUIDs requiredFields hiddenFields lockedAspectRatio \
      autoAdd autoReorder CIMLegend.autoVisibility excludedLayers extentIndicatorsExpanded mapGridsExpanded avoidLabelConflict showRulers \
      showGuides showMargin smallestRulerDivision stretchElements PDFAccessibilityReadingOrder currentPageID pauseAnimatedSymbols \
      pauseDrawing instanceID viewType viewXML customFullExtent validationRules masks altText contentType isCarousel"),
    ("Where the data and its description are kept: what the data shows doesn't change.",
     "serviceLayerID webMapLayerID useServiceLayerIDs useSourceMetadata metadataURI sourceURI sourcePortalUrl associatedFeatureLayerURI \
      attribution maxDisplayCacheAge useServiceCache ignoreRenderingRuleOnIdentify compression compressionQuality autoComputeStatsHistogram \
      autoFillFeatureCache resolution nsamples nBands covariances extent HVDatumTransforms featureDataset customWorkspaceFactoryCLSID queryFields srid sridType \
      spatialStorageType spatialIndexDimension isTableBased OIDFields primaryKeyFields copyLocally shapeFieldName subFields anonymous \
      hideUserProperty password authenticationInfo capabilities gdbVersion culture serviceProvider serviceType serviceName templateUrl \
      tileMatrixSet imageFormat dimensions resourcesURI version build key"),
    ("The application's own settings, and what each is a part of its own of the project.",
     "defaultFolder defaultGeoDatabase defaultToolbox defaultSpatialReference viewLayoutXML forceUpdate readOnly projectMetadata mapContexts \
      defaultScale scaleLevels snapToScales locationDisplayUnit linkCharts standaloneVideos timelines"),
];

/// A value as [`Lost::usual`] writes it; `None` for one that says nothing.
fn said(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => n.as_f64().map(|n| n.to_string()),
        Value::String(s) => Some(s.trim().chars().take(40).collect::<String>()).filter(|s| !s.is_empty()),
        Value::Array(a) => (!a.is_empty()).then(|| "set".to_string()),
        Value::Object(o) => o.iter().any(|(k, v)| k != "type" && said_any(v)).then(|| "set".to_string()),
    }
}

/// Whether `v` holds anything, one level down.
fn said_any(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        _ => true,
    }
}

/// The row of the property `name` of the type `of`. The specification writes some names (`XFieldName`)
/// with a capital that files don't.
pub fn lost(of: &str, name: &str) -> Option<&'static Lost> {
    static BY_NAME: OnceLock<HashMap<&'static str, Vec<&'static Lost>>> = OnceLock::new();
    let rows = BY_NAME.get_or_init(|| {
        let mut out: HashMap<&'static str, Vec<&'static Lost>> = HashMap::new();
        for row in LOST {
            row.names.split_whitespace().for_each(|n| out.entry(n).or_default().push(row));
        }
        out
    });
    rows.get(name)?.iter().find(|r| r.of.is_empty() || r.of.split_whitespace().any(|t| t == of)).copied()
}

/// Rules of label placement that hold for the labels of one kind of feature only, whatever the
/// others' labels have there.
const FOR: &[(&str, &str)] = &[
    (
        "Polygon",
        "labelLargestPolygon avoidPolygonHoles polygonBoundaryWeight boundaryLabelingAllowHoles boundaryLabelingAllowSingleSided \
         boundaryLabelingSingleSidedOnLine avoidOverlappingLabeledPolygonsAsIfHoles polygonAnchorPointPerimeterInset \
         isMinimumSizeBasedOnArea placeOnlyInsidePolygon",
    ),
    (
        "Line",
        "enableConnection connectionType contourMaximumAngle minimumEndOfStreetClearance preferredEndOfStreetClearance preferLabelNearJunction \
         alignLabelToLineDirection canFlipStackedStreetLabel canPlaceLabelOnTopOfFeature allowStraddleStacking",
    ),
];

/// Whether the property `name` of the label rules `v` is one for other features than theirs.
pub fn for_others(name: &str, v: &Value) -> bool {
    let labels = v.get("featureType").and_then(Value::as_str);
    FOR.iter().any(|(kind, names)| labels.is_some_and(|l| l != *kind) && names.split_whitespace().any(|n| n == name))
}

/// What is lost of the value the property `name` of the read object `v`, of the type `of`, has.
pub fn odd(of: &str, name: &str, value: &Value, v: &Value) -> Option<(LossCode, &'static str)> {
    let row = lost(of, name)?;
    if for_others(name, v) {
        return None;
    }
    let value = said(value)?;
    (!row.usual.split_whitespace().any(|u| u == value)).then_some((row.code, row.text))
}

/// Why nothing is said of the property `name` of the type `of`.
#[cfg(test)]
pub fn quiet(of: &str, name: &str) -> Option<&'static str> {
    let own = format!("{of}.{name}");
    QUIET.iter().find(|(_, names)| names.split_whitespace().any(|n| n == name || n == own)).map(|(why, _)| *why)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_property_no_reader_looks_at_is_lost_only_where_it_is_unusual() {
        let none = json!({});
        let labels = |of: &str| odd("CIMMaplexLabelPlacementProperties", "labelLargestPolygon", &json!(false), &json!({"featureType": of}));
        assert!(labels("Polygon").is_some() && labels("Line").is_none());
        assert_eq!(odd("CIMTextSymbol", "wordSpacing", &json!(100), &none), None);
        assert_eq!(odd("CIMTextSymbol", "wordSpacing", &json!(100.0), &none), None);
        assert_eq!(odd("CIMTextSymbol", "wordSpacing", &json!(150), &none).unwrap().0, DroppedArcgisSymbol);
        assert_eq!(odd("CIMTextSymbol", "kerning", &json!(false), &none), None);
        // One type's alone.
        assert_eq!(odd("CIMLegend", "autoVisibility", &json!(true), &none), None);
        assert!(odd("CIMHorizontalLegendItem", "autoVisibility", &json!(true), &none).is_some());
        // Nothing in it.
        for v in [json!(null), json!([]), json!("")] {
            assert_eq!(odd("CIMFeatureLayer", "layerMasks", &v, &none), None);
        }
        assert!(odd("CIMFeatureLayer", "layerMasks", &json!(["CIMPATH=a.json"]), &none).is_some());
    }

    /// A row a reader has made needless would note what is drawn.
    #[test]
    fn what_a_reader_names_has_no_row_for_every_type() {
        let own: Vec<_> = LOST.iter().filter(|r| r.of.is_empty()).map(|r| r.names).chain(QUIET.iter().map(|(_, n)| *n)).collect();
        for n in own.iter().flat_map(|n| n.split_whitespace()) {
            let read = crate::cim::types::READERS.iter().any(|r| r.contains(&format!("\"{n}\"")));
            assert!(!read, "a reader names {n}: give the types it isn't read of, or take its row out");
        }
    }

    #[test]
    fn the_rows_speak_plainly_and_name_a_property_once() {
        for p in crate::cim::enums::PROPERTIES {
            if let crate::cim::enums::Use::Quiet(why) = p.used {
                assert!(why.len() > 20 && why.ends_with('.') && !why.contains("CIM"), "{}: {why}", p.name);
            }
        }
        for row in LOST {
            assert!(!row.text.contains("CIM") && row.text.len() > 8, "{}", row.text);
            for n in row.names.split_whitespace() {
                assert!(!row.of.is_empty() || quiet("", n).is_none(), "{n} is both lost and quiet");
                assert_eq!(
                    LOST.iter().filter(|r| r.of.is_empty() && r.names.split_whitespace().any(|m| m == n)).count(),
                    usize::from(LOST.iter().any(|r| r.of.is_empty() && r.names.split_whitespace().any(|m| m == n))),
                    "{n}"
                );
            }
        }
    }
}
