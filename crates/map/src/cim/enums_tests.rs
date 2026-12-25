use super::*;
use crate::cim::types::{READERS, TYPES};

fn named(word: &str) -> bool {
    READERS.iter().any(|r| r.contains(&format!("\"{word}\"")))
}

#[test]
fn the_lists_are_sorted() {
    assert!(ENUMS.is_sorted_by(|a, b| a.0 < b.0));
    assert!(PROPERTIES.is_sorted_by_key(|p| p.name));
    assert_eq!(property("CIMSolidStroke", "capStyle").map(|p| p.holds), Some("LineCapStyle"));
    assert!(property("CIMSolidStroke", "nothing").is_none() && property("CIMMadeUp", "capStyle").is_none());
    assert!(has(values("LineCapStyle").unwrap(), "Round") && !has(values("LineCapStyle").unwrap(), "Rou"));
}

/// What becomes of each property is what the readers do: one says `Read` as long as a reader names
/// the property, and `Whole` as long as none reads the types that have it.
#[test]
fn every_property_is_used_as_its_row_says() {
    for p in PROPERTIES {
        let read: Vec<bool> = p.types.split(' ').map(|t| TYPES.iter().find(|f| f.name == t).unwrap().read).collect();
        let whole = p.used == Use::Whole;
        assert!(read.iter().all(|r| *r != whole), "{} of {}: `Whole` is for types that aren't read, and only for them", p.name, p.types);
        if !whole {
            assert_eq!(p.used == Use::Read, named(p.name), "{} of {}: should it say `Read`?", p.name, p.types);
        }
        if let Use::Noted { usual, .. } = p.used
            && let Some(all) = values(p.holds)
        {
            assert!(usual.split(' ').any(|u| has(all, u)), "{}: {usual}", p.name);
        }
    }
}

/// A value the specification lists and no reader names is read as whatever the reader takes for the
/// rest. Those are known here, so that a new one is looked at when it comes.
#[test]
fn a_value_no_reader_names_is_a_known_one() {
    let mut found: Vec<(String, String)> = Vec::new();
    for p in PROPERTIES.iter().filter(|p| p.used == Use::Read) {
        let rest: Vec<&str> = values(p.holds).unwrap_or("").split(' ').filter(|v| !v.is_empty() && !named(v)).collect();
        if !rest.is_empty() {
            found.push((format!("{} {}", p.name, p.holds), rest.join(" ")));
        }
    }
    let known: Vec<(String, String)> = THE_REST.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    assert_eq!(found, known);
}

#[rustfmt::skip]
const THE_REST: &[(&str, &str)] = &[
    ("arrangement FixedColorRampArrangementType", "Bivariate"),
    ("arrangement LegendItemArrangement", "LabelPatchDescription LabelDescriptionPatch DescriptionPatchLabel DescriptionLabelPatch"),
    ("balloonStyle BalloonCalloutStyle", "Rectangle"),
    ("blendingMode BlendingMode", "Color Hue Luminosity Saturation LinearLight PinLight"),
    ("clipping PlacementClip", "RemoveIfCenterOutsideBoundary DoNotTouchBoundary DoNotClip"),
    ("clippingMode ClippingMode", "MapExtent CustomShape MapSeries"),
    ("constrainOffset MaplexConstrainOffset", "AboveLine"),
    ("datasetType esriDatasetType", "esriDTAny esriDTContainer esriDTGeo esriDTFeatureDataset esriDTFeatureClass esriDTPlanarGraph esriDTGeometricNetwork esriDTText esriDTRelationshipClass esriDTRasterDataset esriDTRasterBand esriDTTin esriDTCadDrawing esriDTRasterCatalog esriDTTopology esriDTToolbox esriDTTool esriDTNetworkDataset esriDTTerrain esriDTRepresentationClass esriDTCadastralFabric esriDTSchematicDataset esriDTLocator esriDTMap esriDTLayer esriDTStyle esriDTMosaicDataset esriDTLasDataset esriDTLayout esriDTStandaloneTable esriDTUtilityNetwork esriDTDiagramDataset esriDTDiagramFolder esriDTNetworkDiagram esriDTParcelDataset esriDTStandaloneVideo esriDTReport esriDTBIMFile esriDTTraceNetwork esriDTKnowledgeGraph esriDTInvestigation"),
    ("defaultViewingMode MapViewingMode", "SceneLocal SceneGlobal MapStereo"),
    ("displayFiltersType DisplayFilterType", "ByScale"),
    ("elementType GridElementType", "Corner IntersectionPoint"),
    ("featureBlendingMode BlendingMode", "Color Hue Luminosity Saturation LinearLight PinLight"),
    ("featureType esriFeatureType", "esriFTSimple esriFTSimpleJunction esriFTSimpleEdge esriFTComplexJunction esriFTComplexEdge esriFTAnnotation esriFTCoverageAnnotation esriFTDimension esriFTRasterCatalogItem esriFTCatalogDatasetItem esriFTOrientedImageryDatasetItem"),
    ("featureWeight StandardFeatureWeight", "Low"),
    ("featuresToLabel FeaturesToLabel", "MostCurrentTrackFeatures"),
    ("fillingStrategy TableFrameFillingStrategy", "ShowAllRows ShowMapSeriesRows CustomWhereClause"),
    ("fittingStrategy LegendFittingStrategy", "AdjustSize AdjustFrame"),
    ("fittingStrategy ScaleBarFittingStrategy", "AdjustDivision AdjustDivisions AdjustDivisionAndDivisions AdjustFrame FixedWidth FixedHeight FixedBarWidth"),
    ("fittingStrategy TableFrameFittingStrategy", "AdjustSize AdjustFrame"),
    ("fontEffects FontEffects", "Subscript"),
    ("gradientMethod GradientStrokeMethod", "AcrossLine AlongLine"),
    ("hillShadeType ColorizerHillshadeType", "Multidirectional"),
    ("interpolationSpace ColorSpaceType", "Spot"),
    ("labelPosition ScaleBarVerticalPosition", "On OnRight OnLeft"),
    ("layout LinkChartLayoutAlgorithm", "Clustered Organic Hierarchy_TopToBottom Hierarchy_BottomToTop Hierarchy_LeftToRight Hierarchy_RightToLeft Circular_Default Circular_Substructures Organic_Substructures Organic_Clustered_Substructures Organic_Clustered Tree_Multi_Parent_Tree_TopToBottom Tree_Multi_Parent_Tree_BottomToTop Tree_Multi_Parent_Tree_LeftToRight Tree_Multi_Parent_Tree_RightToLeft Tree_Mindmap_TopToBottom Tree_Mindmap_BottomToTop Tree_Mindmap_LeftToRight Tree_Mindmap_RightToLeft Tree_Compact_TopToBottom Tree_Compact_BottomToTop Tree_Compact_LeftToRight Tree_Compact_RightToLeft Balloon_Default Balloon_Ray_Like Radial_Default Radial_Dendrogram Hierarchy_Curves_TopToBottom Hierarchy_Curves_BottomToTop Hierarchy_Curves_LeftToRight Hierarchy_Curves_RightToLeft Hierarchy_Flowchart_TopToBottom Hierarchy_Flowchart_BottomToTop Hierarchy_Flowchart_LeftToRight Hierarchy_Flowchart_RightToLeft"),
    ("linePlacementMethod MaplexLinePlacementMethod", "CenteredCurvedOnLine"),
    ("mapType MapType", "Basemap NetworkDiagram ContainmentMap LinkChart"),
    ("marginType UnitType", "MapUnits PageUnits"),
    ("maximumLabelOverrunUnit MaplexUnit", "MM Inch Percentage"),
    ("method GeometricEffectDonutMethod", "TrueBuffer"),
    ("method PlacementPolygonCenterMethod", "OnPolygon CenterOfMass BoundingBoxCenter"),
    ("numLabelsOption StandardNumLabelsOption", "NoLabelRestrictions OneLabelPerShape OneLabelPerPart"),
    ("placementMethod MaplexOffsetAlongLineMethod", "BeforeStartOfLine AlongLineFromStart AlongLineFromEnd AfterEndOfLine"),
    ("polygonPlacementMethod StandardPolygonPlacementMethod", "AlwaysHorizontal MixedStrategy"),
    ("position PlacementAroundPolygonPosition", "TopLeft TopRight BottomLeft BottomRight"),
    ("primaryOffsetUnit MaplexUnit", "MM Inch Percentage"),
    ("repetitionIntervalUnit MaplexUnit", "MM Inch Percentage"),
    ("resamplingType RasterResamplingType", "BilinearGaussianBlur BilinearGaussianBlurPlus Average Minimum Maximum VectorAverage"),
    ("roundingOption esriRoundingOptionEnum", "esriRoundNumberOfSignificantDigits"),
    ("sortInfo FieldSortInfo", "Asc AscCase DescCase"),
    ("sortOrder SortOrderType", "Ascending Descending"),
    ("source AutoCameraSource", "MapSeriesLink"),
    ("stackAlignment MaplexStackingAlignment", "ChooseBest ConstrainLeftOrRight"),
    ("stretchType RasterStretchType", "HistogramSpecification Count SquareRoot Logarithm"),
    ("style DoubleFillScaleBarStyle", "Hollow"),
    ("textCase TextCase", "LowerCase"),
    ("thinningDistanceUnit MaplexUnit", "MM Inch Percentage"),
    ("unitLabelPosition ScaleBarLabelPosition", "BeforeLabels BeforeAndAfterLabels BeforeAndAfterBar BelowLeft BelowRight BelowEnds OnBarAfterFirstDivision"),
    ("viewingMode MapViewingMode", "SceneLocal SceneGlobal MapStereo"),
    ("workspaceFactory WorkspaceFactory", "OLEDB Tin TrackingServer SqlLite WFS StreamService BIMFile NoSQL BigDataConnection KnowledgeGraph NITF VPF Parquet FileKnowledgeGraph"),
];
