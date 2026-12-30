// CIM v2/v3 layer, map, symbol and renderer specifications
// (https://github.com/Esri/cim-spec). These exceptions are scoped to the
// owning type. A zero or false on an unfamiliar property is still a loss.
use super::Item;

// CIMNumberFormat.md v2/v3. Only the ordinary decimal presentation
// needs no notice. Keep unknown options and non-numeric formats visible.
pub(super) fn plain_number(format: Item<'_>) -> bool {
    format.kind() == "CIMNumericFormat"
        && format.children().into_iter().all(|(key, v)| match key.to_ascii_lowercase().as_str() {
            "type" => true,
            "alignmentoption" => v.text() == "esriAlignRight",
            "alignmentwidth" => v.num() == Some(0.),
            "roundingoption" => v.text() == "esriRoundNumberOfDecimals",
            "roundingvalue" => matches!(v.num(), Some(0. | 6.)),
            "showplussign" | "useseparator" | "zeropad" => !v.enabled(),
            _ => false,
        })
}

fn centered(point: Item<'_>) -> bool {
    point.get("x").num() == Some(0.)
        && point.get("y").num() == Some(0.)
        && point.children().iter().all(|(k, _)| k.eq_ignore_ascii_case("x") || k.eq_ignore_ascii_case("y"))
}

pub(super) fn quiet(owner: Item<'_>, key: &str, value: Item<'_>) -> bool {
    let key = key.to_ascii_lowercase();
    let key = key.as_str();
    let zero = || value.num() == Some(0.);
    let off = || !value.enabled();
    let kind = owner.kind();
    let drawn_marker = matches!(kind, "CIMVectorMarker" | "CIMCharacterMarker");
    let marker = drawn_marker || kind == "CIMPictureMarker";
    match kind {
        "CIMGeometricEffectDashes" => matches!(key, "linedashending" | "controlpointending") && value.text() == "NoConstraint",
        "CIMMap" | "CIMFeatureLayer" | "CIMGroupLayer" | "CIMRasterLayer" => {
            match key {
                // Catalogue, authoring, cache, interaction and 3D state.
                "sourcemodifiedtime"
                | "metadatauri"
                | "usesourcemetadata"
                | "description"
                | "sourceuri"
                | "attribution"
                | "expanded"
                | "showlegends"
                | "displaycachetype"
                | "maxdisplaycacheage"
                | "servicelayerid"
                | "searchable"
                | "showmaptips"
                | "showpopups"
                | "htmlpopupenabled"
                | "autogeneratefeaturetemplates"
                | "featuretemplates"
                | "featurecachetype"
                | "snappable"
                | "layerelevation"
                | "layer3dproperties"
                | "featureelevationexpression"
                | "isflattened"
                | "hotlinkfield"
                | "snappingproperties"
                | "useservicelayerids"
                | "scaledisplayformat"
                | "scalelevels"
                | "enablenavigationbelowground"
                | "nearplaneclipdistancemode"
                | "nearplaneclipdistance"
                | "defaultglobetransparency"
                | "elevationsurfaces"
                | "illumination" => true,
                "layertype" => value.text() == "Operational",
                "minscale" | "maxscale" | "referencescale" | "defaultrotation" | "defaultscale" => zero(),
                "refreshrateunit" => matches!(owner.get("refreshRate").num(), None | Some(-1. | 0.)),
                "selectable" => true,
                "timedisplay" if kind == "CIMMap" && value.kind() == "CIMMapTimeDisplay" => {
                    // CIMMapTimeDisplay may serialize a TimeExtent with just
                    // the Empty flag and neither endpoint. Preserve any other
                    // content as a possible time filter.
                    !value.get("hasLiveData").is_true()
                        && ["currentTimeExtent", "timeValue"].iter().all(|k| {
                            let extent = value.get(k);
                            !extent.present()
                                || (extent.kind() == "TimeExtent"
                                    && extent.children().iter().all(|(key, _)| *key == "type" || key.eq_ignore_ascii_case("empty")))
                        })
                }
                "studyareaspatialrel" => !owner.get("studyArea").present(),
                "selectionsymbol" => !owner.get("useSelectionSymbol").enabled(),
                "displayfilters" => !owner.get("enableDisplayFilters").enabled(),
                "previousobservationscount" => !owner.get("showPreviousObservations").enabled(),
                "labelvisibility"
                | "useselectionsymbol"
                | "enabledisplayfilters"
                | "userealworldsymbolsizes"
                | "showpreviousobservations"
                | "showtracks"
                | "cliptofullextent"
                | "enablewraparound"
                | "simulateoverprint"
                | "includemaximuminscaleranges" => off(),
                "clippingmode" => value.text() == "None",
                "defaultviewingmode" | "maptype" => value.text() == "Map",
                "viewingmode" => value.text() == "2D",
                "colormodel" => value.text() == "RGB",
                "rgbcolorprofile" => matches!(value.text(), "sRGB IEC61966-2-1" | "sRGB IEC61966-2-1 noBPC"),
                "cmykcolorprofile" => owner.get("colorModel").text() == "RGB",
                _ => false,
            }
        }
        "CIMFeatureTable" | "FeatureTable" => match key {
            "studyareaspatialrel" => !owner.get("studyArea").present(),
            "subtypevalue" => !owner.get("useSubtypeValue").enabled(),
            "usesubtypevalue" => off(),
            "editable" | "selectrelateddata" | "displayfield" | "searchorder" | "islicenseddatasource" => true,
            _ => false,
        },
        "CIMLabelClass" => match key {
            "id" | "expressiontitle" => true,
            "featurestolabel" => value.text() == "AllVisibleFeatures",
            "usecodedvalue" => off(),
            _ => false,
        },
        "CIMMaplexGeneralPlacementProperties" | "CIMStandardGeneralPlacementProperties" => match key {
            "keynumbergroups" => owner.list("keyNumberGroups").iter().all(|g| {
                g.kind() == "CIMMaplexKeyNumberGroup"
                    && g.get("name").text() == "Default"
                    && g.get("delimiterCharacter").text() == "."
                    && g.get("horizontalAlignment").text() == "Left"
                    && g.get("maximumNumberOfLines").num() == Some(20.)
                    && g.get("minimumNumberOfLines").num() == Some(2.)
                    && g.get("numberResetType").text() == "None"
            }),
            "drawunplacedlabels" | "rotatelabelwithdisplay" | "allowborderoverlap" => off(),
            "unplacedlabelcolor" => !owner.get("drawUnplacedLabels").is_true(),
            "invertedlabeltolerance" => value.num() == Some(2.),
            "placementquality" => value.text() == "High",
            _ => false,
        },
        "CIMTextSymbol" => match key {
            "anglex" | "angley" | "depth3d" | "offsetz" | "billboardmode3d" | "symbol3dproperties" => true,
            "angle" | "glyphrotation" | "indentafter" | "indentbefore" | "indentfirstline" | "letterspacing" | "linegap" | "offsetx"
            | "offsety" | "shadowoffsetx" | "shadowoffsety" => zero(),
            "shadowcolor" => owner.get("shadowOffsetX").num() == Some(0.) && owner.get("shadowOffsetY").num() == Some(0.),
            "drawglyphsasgeometry" | "ligatures" | "smallcaps" | "strikethrough" | "underline" | "overprint" => off(),
            "letterwidth" | "wordspacing" => value.num() == Some(100.),
            "flipangle" => value.num() == Some(90.),
            "blockprogression" => value.text() == "TTB",
            "fonteffects" | "textcase" => value.text() == "Normal",
            "fontencoding" => value.text() == "Unicode",
            "fonttype" => value.text() == "Unspecified",
            "hinting" => value.text() == "Default",
            "textdirection" => value.text() == "LTR",
            "horizontalalignment" => value.text() == "Center",
            "verticalalignment" => value.text() == "Bottom",
            "linegaptype" => owner.get("lineGap").num() == Some(0.),
            "kerning" => value.is_true(),
            _ => false,
        },
        "CIMMaplexLabelPlacementProperties" | "CIMStandardLabelPlacementProperties" => match key {
            "featuretype" => true,
            "canabbreviatelabel"
            | "cankeynumberlabel"
            | "canoverrunfeature"
            | "canreducefontsize"
            | "canreduceleading"
            | "cantruncatelabel"
            | "canusealternatelabelexpression"
            | "enablepointplacementpriorities"
            | "enablepolygonfixedposition"
            | "enablesecondaryoffset"
            | "repeatlabel"
            | "spreadcharacters"
            | "spreadwords"
            | "thinduplicatelabels"
            | "graticulealignment"
            | "backgroundlabel"
            | "neverremovelabel"
            | "preferlabelnearjunction"
            | "preferlabelnearmapborder"
            | "removeextralinebreaks"
            | "removeextrawhitespace"
            | "useexactsymboloutline"
            | "allowoverlappinglabels" => off(),
            "fontheightreductionlimit" | "fontheightreductionstep" | "fontwidthreductionlimit" | "fontwidthreductionstep" => {
                !owner.get("canReduceFontSize").enabled()
            }
            "truncationmarkercharacter" | "truncationminimumlength" | "truncationpreferredcharacters" => {
                !owner.get("canTruncateLabel").enabled()
            }
            "labelstackingproperties" => !owner.get("canStackLabel").enabled(),
            "rotationproperties" => !value.get("enable").enabled(),
            "offsetalonglineproperties" => {
                value.get("placementMethod").text() == "BestPositionAlongLine"
                    && value.get("distance").num() == Some(0.)
                    && value.get("tolerance").num() == Some(0.)
            }
            "strategypriorities" => ["stacking", "overrun", "fontCompression", "fontReduction", "abbreviation"]
                .iter()
                .enumerate()
                .all(|(i, k)| value.get(k).num() == Some((i + 1) as f64)),
            "pointexternalzonepriorities" if !owner.get("enablePointPlacementPriorities").enabled() => true,
            "pointexternalzonepriorities" | "polygonexternalzones" => zones(value, [4, 2, 1, 3, 5, 7, 8, 6]),
            "polygoninternalzones" => value.get("center").num() == Some(1.) && zones(value, [0; 8]),
            "secondaryoffset" | "secondaryoffsetmaximum" | "secondaryoffsetminimum" => !owner.get("enableSecondaryOffset").enabled(),
            "thinningdistance" | "thinningdistanceunit" => !owner.get("thinDuplicateLabels").enabled(),
            "minimumrepetitioninterval" | "repetitionintervalunit" => !owner.get("repeatLabel").enabled(),
            "maximumlabeloverrun" | "maximumlabeloverrununit" | "allowasymmetricoverrun" => !owner.get("canOverrunFeature").enabled(),
            "maximumwordspacing" => !owner.get("spreadWords").enabled(),
            "maximumcharacterspacing" => !owner.get("spreadCharacters").enabled(),
            "graticulealignmenttype" => !owner.get("graticuleAlignment").enabled(),
            "connectiontype" => !owner.get("enableConnection").enabled(),
            "dictionaryname" => !owner.get("canAbbreviateLabel").enabled(),
            "keynumbergroupname" => !owner.get("canKeyNumberLabel").enabled(),
            "primaryoffsetunit" => owner.get("primaryOffset").num() == Some(0.),
            "minimumfeaturesizeunit" | "isminimumsizebasedonarea" => owner.get("minimumSizeForLabeling").num() == Some(0.),
            "labelbuffer" | "labelpriority" | "minimumsizeforlabeling" | "primaryoffset" | "contourmaximumangle" => zero(),
            _ => false,
        },
        "CIMFieldDescription" => match key {
            "readonly" | "highlight" | "valueasratio" => off(),
            "searchable" | "searchmode" => true,
            _ => false,
        },
        // Explicit class symbols supply the ink. The ramp seeds new classes.
        "CIMRasterClassifyColorizer" | "CIMRasterUniqueValueColorizer" => match key {
            "heading" => true,
            "colorramp" => {
                value.kind().ends_with("ColorRamp") && (!owner.list("groups").is_empty() || !owner.list("classBreaks").is_empty())
            }
            _ => false,
        },
        "CIMRasterClassBreak" | "CIMRasterUniqueValueClass" => key == "editable",
        "CIMClassBreaksRenderer" | "CIMUniqueValueRenderer" => match key {
            "heading" => true,
            "colorramp" => value.kind().ends_with("ColorRamp") && (!owner.list("groups").is_empty() || !owner.list("breaks").is_empty()),
            _ => false,
        },
        "CIMUniqueValueGroup" => key == "heading",
        "CIMSymbolReference" => match key {
            "symbolname" | "stylepath" => true,
            "mindistance" | "maxdistance" => zero(),
            _ => false,
        },
        "CIMSimpleRenderer" | "CIMUniqueValueClass" | "CIMClassBreak" => match key {
            "editable" => true,
            "patch" => value.text() == "Default",
            "description" | "label" => value.text().is_empty(),
            _ => false,
        },
        "CIMPolygonSymbol" | "CIMLineSymbol" | "CIMPointSymbol" => match key {
            // Marker and hatch angles are applied in screen coordinates.
            "anglealignment" if kind != "CIMLineSymbol" => value.text() == "Display",
            "halosize" if kind == "CIMPointSymbol" => value.num() == Some(1.) && !owner.get("haloSymbol").present(),
            "scalex" if kind == "CIMPointSymbol" => value.num() == Some(1.),
            "thumbnailuri" => true,
            "userealworldsymbolsizes" => off(),
            _ => false,
        },
        "CIMSolidFill" | "CIMSolidStroke" | "CIMVectorMarker" | "CIMPictureMarker" | "CIMCharacterMarker" | "CIMHatchFill" => match key {
            "name"
            | "primitivename"
            | "colorlocked"
            | "anchor3d"
            | "height3d"
            | "linestyle3d"
            | "closecaps3d"
            | "anglex"
            | "angley"
            | "dominantsizeaxis3d"
            | "offsetz"
            | "billboardmode3d"
            | "depth3d"
            | "verticalorientation3d" => true,
            "overprint" => off(),
            "rotation" | "offsetx" | "offsety" => zero(),
            "rotateclockwise" => off() || owner.get("rotation").num() == Some(0.),
            "anchorpoint" if marker => centered(value),
            "anchorpointunits" if marker => {
                let point = owner.get("anchorPoint");
                matches!(value.text(), "Relative" | "Absolute") && (!point.present() || centered(point))
            }
            "respectframe" | "scalesymbolsproportionally" if drawn_marker => value.is_true(),
            "fonttype" if kind == "CIMCharacterMarker" => value.text() == "Unspecified",
            "scalex" if kind == "CIMPictureMarker" => value.num() == Some(1.),
            // Map lines and ordinary polygon outlines use round joins.
            "capstyle" | "joinstyle" if kind == "CIMSolidStroke" => value.text() == "Round",
            "miterlimit" if kind == "CIMSolidStroke" => {
                value.num() == Some(10.) && matches!(owner.get("joinStyle").text(), "Round" | "Bevel")
            }

            _ => false,
        },
        _ => false,
    }
}

// CIMLabelPlacement defines the slots. The order and baseline values
// here match uncustomised Maplex settings in the Packt exercise maps.
fn zones(v: Item<'_>, values: [u8; 8]) -> bool {
    ["aboveLeft", "aboveCenter", "aboveRight", "centerRight", "belowRight", "belowCenter", "belowLeft", "centerLeft"]
        .iter()
        .zip(values)
        .all(|(k, n)| v.get(k).num() == Some(f64::from(n)))
}
