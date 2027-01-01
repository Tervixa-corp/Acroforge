//! Pure-Rust OOXML export for Microsoft Excel (`.xlsx`) and PowerPoint (`.pptx`).
//!
//! Zero external ZIP or XML crate dependencies: reuses the pure-Rust CRC32 +
//! `flate2` Deflate ZIP writer pattern from [`crate::export_extra`] and
//! [`crate::export_extra::xml_escape`].

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use acroforge_cos::{Error, Result};
use acroforge_render::TextItem;
use flate2::write::DeflateEncoder;
use flate2::Compression;

use crate::export_extra::xml_escape;
use crate::search::items_to_text;
use crate::session::Session;

/// Default render scale used when rasterizing PDF pages into `.pptx` slides.
const DEFAULT_PPTX_SCALE: f64 = 1.5;
/// Hard dimension cap (px) per slide image to keep `.pptx` exports compact.
const PPTX_MAX_IMAGE_DIM: u32 = 1600;

/// Export extracted tabular/line text across all PDF pages into a genuine OOXML `.xlsx` file.
///
/// Each PDF page becomes its own worksheet with a column-alignment heuristic so
/// spatially separated values land in adjacent spreadsheet columns and numeric
/// strings are stored as true numeric cells.
pub fn document_xlsx(session: &Session, title: &str, path: impl AsRef<Path>) -> Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    let bytes = document_xlsx_bytes(session, title)?;
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Build an OOXML `.xlsx` workbook in memory.
pub fn document_xlsx_bytes(session: &Session, title: &str) -> Result<Vec<u8>> {
    let page_count = session.page_count().max(1);
    let mut shared_strings: Vec<String> = Vec::new();
    let mut string_index: HashMap<String, usize> = HashMap::new();
    let mut intern = |s: &str| -> usize {
        if let Some(&idx) = string_index.get(s) {
            return idx;
        }
        let idx = shared_strings.len();
        shared_strings.push(s.to_string());
        string_index.insert(s.to_string(), idx);
        idx
    };

    let mut sheet_names: Vec<String> = Vec::with_capacity(page_count);
    let mut sheet_xmls: Vec<String> = Vec::with_capacity(page_count);

    for idx in 0..page_count {
        let items = if idx < session.page_count() {
            session.page_text(idx)?
        } else {
            Vec::new()
        };
        let sheet_name = make_sheet_name(title, idx, page_count);
        sheet_names.push(sheet_name);

        let grid = extract_page_grid(&items);
        let xml = build_worksheet_xml(&grid, &mut intern);
        sheet_xmls.push(xml);
    }

    let mut shared_xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n",
    );
    shared_xml.push_str(&format!(
        "<sst xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" count=\"{}\" uniqueCount=\"{}\">",
        shared_strings.len(),
        shared_strings.len()
    ));
    for s in &shared_strings {
        shared_xml.push_str(&format!(
            "<si><t xml:space=\"preserve\">{}</t></si>",
            xml_escape(s)
        ));
    }
    shared_xml.push_str("</sst>");

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">
  <fonts count="2">
    <font><sz val="10"/><name val="Calibri"/></font>
    <font><b/><sz val="10"/><name val="Calibri"/></font>
  </fonts>
  <fills count="3">
    <fill><patternFill patternType="none"/></fill>
    <fill><patternFill patternType="gray125"/></fill>
    <fill><patternFill patternType="solid"><fgColor rgb="FFF1F5F9"/></patternFill></fill>
  </fills>
  <borders count="2">
    <border><left/><right/><top/><bottom/><diagonal/></border>
    <border>
      <left style="thin"><color rgb="FFCBD5E1"/></left>
      <right style="thin"><color rgb="FFCBD5E1"/></right>
      <top style="thin"><color rgb="FFCBD5E1"/></top>
      <bottom style="thin"><color rgb="FFCBD5E1"/></bottom>
      <diagonal/>
    </border>
  </borders>
  <cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs>
  <cellXfs count="2">
    <xf numFmtId="0" fontId="0" fillId="0" borderId="1" xfId="0" applyBorder="1"/>
    <xf numFmtId="0" fontId="1" fillId="2" borderId="1" xfId="0" applyFont="1" applyFill="1" applyBorder="1"/>
  </cellXfs>
  <cellStyles count="1"><cellStyle name="Normal" xfId="0" builtinId="0"/></cellStyles>
</styleSheet>"#;

    let mut workbook_sheets = String::new();
    let mut wb_rels = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\n",
    );
    let mut overrides = String::new();

    for (i, name) in sheet_names.iter().enumerate() {
        let sheet_num = i + 1;
        workbook_sheets.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{sheet_num}\" r:id=\"rId{sheet_num}\"/>",
            xml_escape(name)
        ));
        wb_rels.push_str(&format!(
            "  <Relationship Id=\"rId{sheet_num}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{sheet_num}.xml\"/>\n"
        ));
        overrides.push_str(&format!(
            "  <Override PartName=\"/xl/worksheets/sheet{sheet_num}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>\n"
        ));
    }

    let styles_rid = sheet_names.len() + 1;
    let ss_rid = sheet_names.len() + 2;
    wb_rels.push_str(&format!(
        "  <Relationship Id=\"rId{styles_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\n\
         <Relationship Id=\"rId{ss_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/sharedStrings\" Target=\"sharedStrings.xml\"/>\n\
         </Relationships>"
    ));

    let workbook_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\n\
         <sheets>{workbook_sheets}</sheets>\n\
         </workbook>"
    );

    let content_types = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\n\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\n\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>\n\
         <Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>\n\
         <Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>\n\
         <Override PartName=\"/xl/sharedStrings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml\"/>\n\
         {overrides}\
         </Types>"
    );

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
</Relationships>"#;

    let mut owned_entries: Vec<(String, Vec<u8>, bool)> = Vec::with_capacity(6 + sheet_xmls.len());
    owned_entries.push(("[Content_Types].xml".into(), content_types.into_bytes(), true));
    owned_entries.push(("_rels/.rels".into(), root_rels.as_bytes().to_vec(), true));
    owned_entries.push(("xl/workbook.xml".into(), workbook_xml.into_bytes(), true));
    owned_entries.push(("xl/_rels/workbook.xml.rels".into(), wb_rels.into_bytes(), true));
    owned_entries.push(("xl/styles.xml".into(), styles_xml.as_bytes().to_vec(), true));
    owned_entries.push(("xl/sharedStrings.xml".into(), shared_xml.into_bytes(), true));
    for (i, xml) in sheet_xmls.into_iter().enumerate() {
        owned_entries.push((format!("xl/worksheets/sheet{}.xml", i + 1), xml.into_bytes(), true));
    }

    build_zip(&owned_entries)
}

/// Export all PDF pages into a genuine OOXML `.pptx` presentation containing
/// per-page raster PNG slide images and editable text frames.
pub fn document_pptx(session: &Session, title: &str, path: impl AsRef<Path>) -> Result<PathBuf> {
    document_pptx_with_scale(session, title, DEFAULT_PPTX_SCALE, path)
}

/// Export all PDF pages into a `.pptx` file using an explicit raster render scale.
pub fn document_pptx_with_scale(
    session: &Session,
    title: &str,
    scale: f64,
    path: impl AsRef<Path>,
) -> Result<PathBuf> {
    let path = path.as_ref().to_path_buf();
    let bytes = document_pptx_bytes_scaled(session, title, scale)?;
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// Build an OOXML `.pptx` slide deck in memory at the default render scale.
pub fn document_pptx_bytes(session: &Session, title: &str) -> Result<Vec<u8>> {
    document_pptx_bytes_scaled(session, title, DEFAULT_PPTX_SCALE)
}

fn document_pptx_bytes_scaled(session: &Session, title: &str, scale: f64) -> Result<Vec<u8>> {
    let page_count = session.page_count();
    if page_count == 0 {
        return Err(Error::Unsupported("cannot export empty PDF to PPTX".into()));
    }
    let scale = scale.clamp(0.4, 3.0);

    // Widescreen 16:9 canvas (13.333in x 7.5in in EMU).
    let slide_cx: i64 = 12_192_000;
    let slide_cy: i64 = 6_858_000;
    let margin: i64 = 304_800; // 0.33in

    let mut owned_entries: Vec<(String, Vec<u8>, bool)> = Vec::new();
    let mut slide_id_list = String::new();
    let mut pres_rels_extra = String::new();
    let mut content_overrides = String::new();

    for idx in 0..page_count {
        let slide_num = idx + 1;
        let pix = session.render(idx, scale, PPTX_MAX_IMAGE_DIM)?;
        let img_w = pix.width().max(1) as f64;
        let img_h = pix.height().max(1) as f64;
        let png_bytes = pix
            .encode_png()
            .map_err(|e| Error::Filter(format!("PNG encode failed for slide {slide_num}: {e}")))?;

        let text = items_to_text(&session.page_text(idx)?);
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();

        let has_text = !lines.is_empty();
        // Reserve right-hand editable text frame when the page carries extractable text
        // so neither the raster preview nor the editable text overlaps.
        let (pic_area_x, pic_area_y, pic_area_w, pic_area_h) = if has_text {
            (
                margin,
                margin,
                (slide_cx as f64 * 0.62) as i64 - margin,
                slide_cy - margin * 2,
            )
        } else {
            (margin, margin, slide_cx - margin * 2, slide_cy - margin * 2)
        };

        let fit_scale = (pic_area_w as f64 / img_w).min(pic_area_h as f64 / img_h);
        let pic_w = (img_w * fit_scale).round().max(1.0) as i64;
        let pic_h = (img_h * fit_scale).round().max(1.0) as i64;
        let pic_x = pic_area_x + (pic_area_w - pic_w) / 2;
        let pic_y = pic_area_y + (pic_area_h - pic_h) / 2;

        let text_x = pic_area_x + pic_area_w + margin;
        let text_y = margin;
        let text_w = (slide_cx - margin - text_x).max(1_000_000);
        let text_h = slide_cy - margin * 2;

        let heading = if title.trim().is_empty() {
            format!("Page {slide_num}")
        } else {
            format!("{} — Page {slide_num}", title.trim())
        };

        let mut tx_paragraphs = format!(
            "<a:p><a:r><a:rPr lang=\"en-US\" sz=\"1400\" b=\"1\"><a:solidFill><a:srgbClr val=\"0F172A\"/></a:solidFill></a:rPr><a:t>{}</a:t></a:r></a:p>",
            xml_escape(&heading)
        );
        if has_text {
            for line in lines.iter().take(60) {
                tx_paragraphs.push_str(&format!(
                    "<a:p><a:r><a:rPr lang=\"en-US\" sz=\"1000\"><a:solidFill><a:srgbClr val=\"334155\"/></a:solidFill></a:rPr><a:t xml:space=\"preserve\">{}</a:t></a:r></a:p>",
                    xml_escape(line)
                ));
            }
        }

        let text_shape = if has_text {
            format!(
                r#"<p:sp>
      <p:nvSpPr>
        <p:cNvPr id="3" name="PageText{slide_num}"/>
        <p:cNvSpPr txBox="1"/>
        <p:nvPr/>
      </p:nvSpPr>
      <p:spPr>
        <a:xfrm><a:off x="{text_x}" y="{text_y}"/><a:ext cx="{text_w}" cy="{text_h}"/></a:xfrm>
        <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
        <a:solidFill><a:srgbClr val="F8FAFC"/></a:solidFill>
        <a:ln w="9525"><a:solidFill><a:srgbClr val="CBD5E1"/></a:solidFill></a:ln>
      </p:spPr>
      <p:txBody>
        <a:bodyPr wrap="square" lIns="127000" tIns="127000" rIns="127000" bIns="127000"/>
        <a:lstStyle/>
        {tx_paragraphs}
      </p:txBody>
    </p:sp>"#
            )
        } else {
            format!(
                r#"<p:sp>
      <p:nvSpPr>
        <p:cNvPr id="3" name="PageCaption{slide_num}"/>
        <p:cNvSpPr txBox="1"/>
        <p:nvPr/>
      </p:nvSpPr>
      <p:spPr>
        <a:xfrm><a:off x="{margin}" y="{}"/><a:ext cx="{}" cy="254000"/></a:xfrm>
        <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
        <a:noFill/>
      </p:spPr>
      <p:txBody>
        <a:bodyPr wrap="square"/>
        <a:lstStyle/>
        {tx_paragraphs}
      </p:txBody>
    </p:sp>"#,
                slide_cy - 280_000,
                slide_cx - margin * 2
            )
        };

        let slide_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sld xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
       xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:bg><p:bgPr><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill><a:effectLst/></p:bgPr></p:bg>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>
      <p:pic>
        <p:nvPicPr>
          <p:cNvPr id="2" name="SlideImage{slide_num}.png"/>
          <p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr>
          <p:nvPr/>
        </p:nvPicPr>
        <p:blipFill>
          <a:blip r:embed="rId2"/>
          <a:stretch><a:fillRect/></a:stretch>
        </p:blipFill>
        <p:spPr>
          <a:xfrm><a:off x="{pic_x}" y="{pic_y}"/><a:ext cx="{pic_w}" cy="{pic_h}"/></a:xfrm>
          <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
          <a:ln w="9525"><a:solidFill><a:srgbClr val="E2E8F0"/></a:solidFill></a:ln>
        </p:spPr>
      </p:pic>
      {text_shape}
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sld>"#
        );

        let slide_rels = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="../media/slide{slide_num}.png"/>
</Relationships>"#
        );

        let pres_rid = idx + 2; // rId1 reserved for slideMaster1
        let slide_id = 256 + idx as u32;
        slide_id_list.push_str(&format!(
            "<p:sldId id=\"{slide_id}\" r:id=\"rId{pres_rid}\"/>"
        ));
        pres_rels_extra.push_str(&format!(
            "  <Relationship Id=\"rId{pres_rid}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide\" Target=\"slides/slide{slide_num}.xml\"/>\n"
        ));
        content_overrides.push_str(&format!(
            "  <Override PartName=\"/ppt/slides/slide{slide_num}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.presentationml.slide+xml\"/>\n"
        ));

        owned_entries.push((format!("ppt/slides/slide{slide_num}.xml"), slide_xml.into_bytes(), true));
        owned_entries.push((format!("ppt/slides/_rels/slide{slide_num}.xml.rels"), slide_rels.into_bytes(), true));
        // PNG is already zlib-compressed; store verbatim to avoid wasting CPU.
        owned_entries.push((format!("ppt/media/slide{slide_num}.png"), png_bytes, false));
    }

    let theme_rid = page_count + 2;
    let presentation_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:presentation xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
                xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst>
  <p:sldIdLst>{slide_id_list}</p:sldIdLst>
  <p:sldSz cx="{slide_cx}" cy="{slide_cy}"/>
  <p:notesSz cx="6858000" cy="9144000"/>
</p:presentation>"#
    );

    let pres_rels = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="slideMasters/slideMaster1.xml"/>
{pres_rels_extra}  <Relationship Id="rId{theme_rid}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>
</Relationships>"#
    );

    let slide_master_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldMaster xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
             xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
             xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main">
  <p:cSld>
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>
    </p:spTree>
  </p:cSld>
  <p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>
  <p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/></p:sldLayoutIdLst>
</p:sldMaster>"#;

    let slide_master_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout" Target="../slideLayouts/slideLayout1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="../theme/theme1.xml"/>
</Relationships>"#;

    let slide_layout_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<p:sldLayout xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
             xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
             xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" type="blank">
  <p:cSld name="Blank">
    <p:spTree>
      <p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>
      <p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>
    </p:spTree>
  </p:cSld>
  <p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>
</p:sldLayout>"#;

    let slide_layout_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster" Target="../slideMasters/slideMaster1.xml"/>
</Relationships>"#;

    let theme_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="AcroForge">
  <a:themeElements>
    <a:clrScheme name="AcroForge">
      <a:dk1><a:srgbClr val="0F172A"/></a:dk1>
      <a:lt1><a:srgbClr val="FFFFFF"/></a:lt1>
      <a:dk2><a:srgbClr val="334155"/></a:dk2>
      <a:lt2><a:srgbClr val="F1F5F9"/></a:lt2>
      <a:accent1><a:srgbClr val="1757F5"/></a:accent1>
      <a:accent2><a:srgbClr val="0EA5E9"/></a:accent2>
      <a:accent3><a:srgbClr val="10B981"/></a:accent3>
      <a:accent4><a:srgbClr val="F59E0B"/></a:accent4>
      <a:accent5><a:srgbClr val="EF4444"/></a:accent5>
      <a:accent6><a:srgbClr val="64748B"/></a:accent6>
      <a:hlink><a:srgbClr val="1757F5"/></a:hlink>
      <a:folHlink><a:srgbClr val="6366F1"/></a:folHlink>
    </a:clrScheme>
    <a:fontScheme name="AcroForge">
      <a:majorFont><a:latin typeface="Calibri"/></a:majorFont>
      <a:minorFont><a:latin typeface="Calibri"/></a:minorFont>
    </a:fontScheme>
    <a:fmtScheme name="AcroForge">
      <a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst>
      <a:lnStyleLst><a:ln w="9525"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="19050"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="25400"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst>
      <a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst>
      <a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst>
    </a:fmtScheme>
  </a:themeElements>
</a:theme>"#;

    let content_types = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Default Extension="png" ContentType="image/png"/>
  <Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>
  <Override PartName="/ppt/slideMasters/slideMaster1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml"/>
  <Override PartName="/ppt/slideLayouts/slideLayout1.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml"/>
  <Override PartName="/ppt/theme/theme1.xml" ContentType="application/vnd.openxmlformats-officedocument.theme+xml"/>
{content_overrides}</Types>"#
    );

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="ppt/presentation.xml"/>
</Relationships>"#;

    let mut all_entries = Vec::with_capacity(9 + owned_entries.len());
    all_entries.push(("[Content_Types].xml".into(), content_types.into_bytes(), true));
    all_entries.push(("_rels/.rels".into(), root_rels.as_bytes().to_vec(), true));
    all_entries.push(("ppt/presentation.xml".into(), presentation_xml.into_bytes(), true));
    all_entries.push(("ppt/_rels/presentation.xml.rels".into(), pres_rels.into_bytes(), true));
    all_entries.push(("ppt/slideMasters/slideMaster1.xml".into(), slide_master_xml.as_bytes().to_vec(), true));
    all_entries.push(("ppt/slideMasters/_rels/slideMaster1.xml.rels".into(), slide_master_rels.as_bytes().to_vec(), true));
    all_entries.push(("ppt/slideLayouts/slideLayout1.xml".into(), slide_layout_xml.as_bytes().to_vec(), true));
    all_entries.push(("ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(), slide_layout_rels.as_bytes().to_vec(), true));
    all_entries.push(("ppt/theme/theme1.xml".into(), theme_xml.as_bytes().to_vec(), true));
    all_entries.extend(owned_entries);

    build_zip(&all_entries)
}

// ---------------------------------------------------------------------------
// Table / Grid Extraction Heuristic for .xlsx
// ---------------------------------------------------------------------------

struct RawSpan {
    x0: f64,
    text: String,
}

fn extract_page_grid(items: &[TextItem]) -> Vec<Vec<String>> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<&TextItem> = items
        .iter()
        .filter(|it| !it.text.is_empty())
        .collect();
    if order.is_empty() {
        return Vec::new();
    }
    order.sort_by(|a, b| {
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });

    // Step 1: Group glyphs into visual rows by baseline Y proximity.
    let mut rows: Vec<Vec<&TextItem>> = Vec::new();
    let mut row_y: Vec<f64> = Vec::new();
    for item in order {
        let tol = (item.size * 0.55).max(3.0);
        if let Some(last_y) = row_y.last_mut() {
            if (item.y - *last_y).abs() <= tol {
                if let Some(r) = rows.last_mut() {
                    r.push(item);
                }
                continue;
            }
        }
        row_y.push(item.y);
        rows.push(vec![item]);
    }

    // Step 2: Within each row, split on wide horizontal gaps into candidate cells.
    let mut row_spans: Vec<Vec<RawSpan>> = Vec::with_capacity(rows.len());
    for mut row in rows {
        row.sort_by(|a, b| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal));
        let mut spans: Vec<RawSpan> = Vec::new();
        let mut prev_end = 0.0f64;
        let mut prev_size = 10.0f64;
        for item in row {
            let size = item.size.max(prev_size).max(1.0);
            if let Some(last) = spans.last_mut() {
                let gap = item.x - prev_end;
                let cell_break = (size * 1.15).max(8.0);
                let word_break = (size * 0.18).max(1.2);
                if gap <= cell_break {
                    if gap > word_break && !last.text.ends_with(' ') && !item.text.starts_with(' ') {
                        last.text.push(' ');
                    }
                    last.text.push_str(&item.text);
                    prev_end = prev_end.max(item.end_x);
                    prev_size = item.size.max(1.0);
                    continue;
                }
            }
            spans.push(RawSpan {
                x0: item.x,
                text: item.text.clone(),
            });
            prev_end = item.end_x;
            prev_size = item.size.max(1.0);
        }
        let cleaned: Vec<RawSpan> = spans
            .into_iter()
            .filter_map(|mut sp| {
                let trimmed = sp.text.trim().to_string();
                if trimmed.is_empty() {
                    None
                } else {
                    sp.text = trimmed;
                    Some(sp)
                }
            })
            .collect();
        if !cleaned.is_empty() {
            row_spans.push(cleaned);
        }
    }

    if row_spans.is_empty() {
        return Vec::new();
    }

    // Step 3: Cluster span start coordinates into shared column anchors so aligned
    // table cells snap to the same spreadsheet column.
    let mut xs: Vec<f64> = row_spans
        .iter()
        .flat_map(|r| r.iter().map(|s| s.x0))
        .collect();
    xs.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    let mut anchors: Vec<f64> = Vec::new();
    let col_tol = 14.0f64;
    for x in xs {
        if let Some(last) = anchors.last_mut() {
            if (x - *last).abs() <= col_tol {
                continue;
            }
        }
        anchors.push(x);
    }

    // Single-column documents stay clean in column A.
    let num_cols = anchors.len().max(1);
    let mut grid = Vec::with_capacity(row_spans.len());
    for spans in row_spans {
        let mut row = vec![String::new(); num_cols];
        for sp in spans {
            let col = anchors
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    ((*a - sp.x0).abs())
                        .partial_cmp(&((*b - sp.x0).abs()))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .map(|(i, _)| i)
                .unwrap_or(0);
            if row[col].is_empty() {
                row[col] = sp.text;
            } else {
                row[col].push(' ');
                row[col].push_str(&sp.text);
            }
        }
        grid.push(row);
    }
    grid
}

fn build_worksheet_xml(grid: &[Vec<String>], intern: &mut impl FnMut(&str) -> usize) -> String {
    let max_cols = grid.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
    let max_rows = grid.len().max(1);
    let dim_ref = format!("A1:{}", cell_ref(max_cols - 1, max_rows - 1));

    let mut col_widths = vec![12.0f64; max_cols];
    for row in grid {
        for (c, val) in row.iter().enumerate() {
            let w = (val.chars().count() as f64 + 2.5).clamp(10.0, 64.0);
            if w > col_widths[c] {
                col_widths[c] = w;
            }
        }
    }

    let mut cols_xml = String::from("<cols>");
    for (c, w) in col_widths.iter().enumerate() {
        let idx = c + 1;
        cols_xml.push_str(&format!(
            "<col min=\"{idx}\" max=\"{idx}\" width=\"{w:.1}\" customWidth=\"1\"/>"
        ));
    }
    cols_xml.push_str("</cols>");

    let mut sheet_data = String::from("<sheetData>");
    for (r_idx, row) in grid.iter().enumerate() {
        let row_num = r_idx + 1;
        let style_id = if r_idx == 0 { 1 } else { 0 };
        sheet_data.push_str(&format!("<row r=\"{row_num}\">"));
        for (c_idx, val) in row.iter().enumerate() {
            if val.is_empty() {
                continue;
            }
            let r_ref = cell_ref(c_idx, r_idx);
            if let Some(num) = parse_excel_number(val) {
                sheet_data.push_str(&format!(
                    "<c r=\"{r_ref}\" s=\"{style_id}\"><v>{num}</v></c>"
                ));
            } else {
                let ss_idx = intern(val);
                sheet_data.push_str(&format!(
                    "<c r=\"{r_ref}\" s=\"{style_id}\" t=\"s\"><v>{ss_idx}</v></c>"
                ));
            }
        }
        sheet_data.push_str("</row>");
    }
    sheet_data.push_str("</sheetData>");

    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\n\
         <dimension ref=\"{dim_ref}\"/>\n\
         {cols_xml}\n\
         {sheet_data}\n\
         </worksheet>"
    )
}

fn parse_excel_number(s: &str) -> Option<f64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean = trimmed.replace(',', "");
    // Preserve identifiers with leading zeros (e.g. postal codes "00712").
    let unsigned = clean.strip_prefix('-').unwrap_or(&clean);
    if unsigned.len() > 1 && unsigned.starts_with('0') && !unsigned.starts_with("0.") {
        return None;
    }
    let v = clean.parse::<f64>().ok()?;
    if v.is_finite() { Some(v) } else { None }
}

fn cell_ref(col_0based: usize, row_0based: usize) -> String {
    let mut n = col_0based;
    let mut letters = Vec::new();
    loop {
        letters.push((b'A' + (n % 26) as u8) as char);
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }
    letters.reverse();
    let col: String = letters.into_iter().collect();
    format!("{col}{}", row_0based + 1)
}

fn make_sheet_name(title: &str, page_idx: usize, page_count: usize) -> String {
    if page_count == 1 && !title.trim().is_empty() {
        let cleaned: String = title
            .trim()
            .chars()
            .filter(|c| !matches!(c, '\\' | '/' | '?' | '*' | '[' | ']' | ':'))
            .take(31)
            .collect();
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    format!("Page {}", page_idx + 1)
}

// ---------------------------------------------------------------------------
// Pure-Rust ZIP builder (reusing export_extra.rs CRC32/Deflate pattern)
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg() & 0xEDB8_8320;
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

fn build_zip(entries: &[(String, Vec<u8>, bool)]) -> Result<Vec<u8>> {
    if entries.len() > u16::MAX as usize {
        return Err(Error::Filter("ZIP entry count exceeds u16 limit".into()));
    }
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data, compress) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| Error::Filter("ZIP entry name too long".into()))?;
        let data_len = u32::try_from(data.len())
            .map_err(|_| Error::Filter("ZIP entry exceeds 4 GiB limit".into()))?;
        let checksum = crc32(data);
        let (method, payload): (u16, Vec<u8>) = if *compress {
            let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
            encoder
                .write_all(data)
                .map_err(|e| Error::Filter(format!("deflate failed: {e}")))?;
            let comp = encoder
                .finish()
                .map_err(|e| Error::Filter(format!("deflate finish failed: {e}")))?;
            (8u16, comp)
        } else {
            (0u16, data.clone())
        };
        let comp_len = u32::try_from(payload.len())
            .map_err(|_| Error::Filter("ZIP compressed payload exceeds 4 GiB limit".into()))?;
        let local_offset = u32::try_from(out.len())
            .map_err(|_| Error::Filter("ZIP archive exceeds 4 GiB limit".into()))?;

        // Local file header
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&comp_len.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&payload);

        // Central directory header
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&method.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&checksum.to_le_bytes());
        central.extend_from_slice(&comp_len.to_le_bytes());
        central.extend_from_slice(&data_len.to_le_bytes());
        central.extend_from_slice(&name_len.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&local_offset.to_le_bytes());
        central.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| Error::Filter("ZIP central directory offset exceeds 4 GiB limit".into()))?;
    let cd_size = u32::try_from(central.len())
        .map_err(|_| Error::Filter("ZIP central directory exceeds 4 GiB limit".into()))?;
    out.extend_from_slice(&central);

    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use acroforge_cos::{Dict, Object, PdfBuilder};

    fn table_pdf_bytes() -> Vec<u8> {
        let mut b = PdfBuilder::new();
        let font = b.add(Object::dict([
            ("Type", Object::name("Font")),
            ("Subtype", Object::name("Type1")),
            ("BaseFont", Object::name("Helvetica")),
            ("Encoding", Object::name("WinAnsiEncoding")),
        ]));
        let mut fonts = Dict::new();
        fonts.insert("F1".into(), Object::Ref(font));
        let mut res = Dict::new();
        res.insert("Font".into(), Object::Dict(fonts));

        let stream = concat!(
            "BT /F1 11 Tf\n",
            "1 0 0 1 60 720 Tm (Item) Tj\n",
            "1 0 0 1 220 720 Tm (Qty) Tj\n",
            "1 0 0 1 340 720 Tm (Total) Tj\n",
            "1 0 0 1 60 698 Tm (Widget) Tj\n",
            "1 0 0 1 220 698 Tm (4) Tj\n",
            "1 0 0 1 340 698 Tm (199.50) Tj\n",
            "1 0 0 1 60 676 Tm (Cable) Tj\n",
            "1 0 0 1 220 676 Tm (10) Tj\n",
            "1 0 0 1 340 676 Tm (45.00) Tj\n",
            "ET\n",
        );
        let content = b.add_stream(Dict::new(), stream.as_bytes().to_vec());
        let pages_ref = b.add(Object::Null);
        let page = b.add(Object::dict([
            ("Type", Object::name("Page")),
            ("Parent", Object::Ref(pages_ref)),
            ("MediaBox", Object::Array(vec![Object::Int(0), Object::Int(0), Object::Int(612), Object::Int(792)])),
            ("Resources", Object::Dict(res)),
            ("Contents", Object::Ref(content)),
        ]));
        b.set(
            pages_ref,
            Object::dict([
                ("Type", Object::name("Pages")),
                ("Kids", Object::Array(vec![Object::Ref(page)])),
                ("Count", Object::Int(1)),
            ]),
        );
        let root = b.add(Object::dict([
            ("Type", Object::name("Catalog")),
            ("Pages", Object::Ref(pages_ref)),
        ]));
        b.root = Some(root);
        b.finish().unwrap()
    }

    fn zip_entry_names(zip: &[u8]) -> Vec<String> {
        let mut names = Vec::new();
        let mut i = 0usize;
        while i + 30 <= zip.len() {
            if &zip[i..i + 4] != &[0x50, 0x4B, 0x03, 0x04] {
                break;
            }
            let comp_len = u32::from_le_bytes([zip[i + 18], zip[i + 19], zip[i + 20], zip[i + 21]]) as usize;
            let name_len = u16::from_le_bytes([zip[i + 26], zip[i + 27]]) as usize;
            let extra_len = u16::from_le_bytes([zip[i + 28], zip[i + 29]]) as usize;
            let name_start = i + 30;
            let name_end = name_start + name_len;
            names.push(String::from_utf8_lossy(&zip[name_start..name_end]).into_owned());
            i = name_end + extra_len + comp_len;
        }
        names
    }

    fn zip_entry_text(zip: &[u8], target: &str) -> String {
        let mut i = 0usize;
        while i + 30 <= zip.len() {
            if &zip[i..i + 4] != &[0x50, 0x4B, 0x03, 0x04] {
                break;
            }
            let method = u16::from_le_bytes([zip[i + 8], zip[i + 9]]);
            let comp_len = u32::from_le_bytes([zip[i + 18], zip[i + 19], zip[i + 20], zip[i + 21]]) as usize;
            let name_len = u16::from_le_bytes([zip[i + 26], zip[i + 27]]) as usize;
            let extra_len = u16::from_le_bytes([zip[i + 28], zip[i + 29]]) as usize;
            let name_start = i + 30;
            let name_end = name_start + name_len;
            let name = String::from_utf8_lossy(&zip[name_start..name_end]);
            let data_start = name_end + extra_len;
            let data = &zip[data_start..data_start + comp_len];
            if name == target {
                if method == 0 {
                    return String::from_utf8_lossy(data).into_owned();
                }
                use std::io::Read;
                let mut dec = flate2::read::DeflateDecoder::new(data);
                let mut out = String::new();
                dec.read_to_string(&mut out).unwrap();
                return out;
            }
            i = data_start + comp_len;
        }
        panic!("entry {target} not found in ZIP");
    }

    #[test]
    fn cell_ref_and_numbers_behave_properly() {
        assert_eq!(cell_ref(0, 0), "A1");
        assert_eq!(cell_ref(25, 4), "Z5");
        assert_eq!(cell_ref(26, 9), "AA10");
        assert_eq!(parse_excel_number("1,234.50"), Some(1234.5));
        assert_eq!(parse_excel_number("00712"), None);
        assert_eq!(parse_excel_number("Widget"), None);
    }

    #[test]
    fn exports_valid_xlsx_with_multi_column_grid_and_numeric_cells() {
        let session = Session::from_bytes(table_pdf_bytes(), None).unwrap();
        let bytes = document_xlsx_bytes(&session, "Sales Report").unwrap();
        assert_eq!(&bytes[..4], &[0x50, 0x4B, 0x03, 0x04]);

        let names = zip_entry_names(&bytes);
        for required in [
            "[Content_Types].xml",
            "_rels/.rels",
            "xl/workbook.xml",
            "xl/_rels/workbook.xml.rels",
            "xl/styles.xml",
            "xl/sharedStrings.xml",
            "xl/worksheets/sheet1.xml",
        ] {
            assert!(names.iter().any(|n| n == required), "missing {required} in {names:?}");
        }

        let ss = zip_entry_text(&bytes, "xl/sharedStrings.xml");
        assert!(ss.contains("Item") && ss.contains("Widget") && ss.contains("Total"), "{ss}");
        let sheet = zip_entry_text(&bytes, "xl/worksheets/sheet1.xml");
        assert!(sheet.contains("B2") && sheet.contains("<v>4</v>"), "expected numeric qty in B2: {sheet}");
        assert!(sheet.contains("C2") && sheet.contains("<v>199.5</v>"), "expected numeric total in C2: {sheet}");

        let dir = std::env::temp_dir().join("acroforge-export-office-xlsx-test");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("sales.xlsx");
        document_xlsx(&session, "Sales Report", &out).unwrap();
        assert!(std::fs::read(&out).unwrap().len() > 400);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn exports_valid_pptx_with_slide_images_and_text_frames() {
        let session = Session::from_bytes(table_pdf_bytes(), None).unwrap();
        let bytes = document_pptx_bytes(&session, "Deck").unwrap();
        assert_eq!(&bytes[..4], &[0x50, 0x4B, 0x03, 0x04]);

        let names = zip_entry_names(&bytes);
        for required in [
            "[Content_Types].xml",
            "_rels/.rels",
            "ppt/presentation.xml",
            "ppt/_rels/presentation.xml.rels",
            "ppt/slideMasters/slideMaster1.xml",
            "ppt/slideLayouts/slideLayout1.xml",
            "ppt/theme/theme1.xml",
            "ppt/slides/slide1.xml",
            "ppt/slides/_rels/slide1.xml.rels",
            "ppt/media/slide1.png",
        ] {
            assert!(names.iter().any(|n| n == required), "missing {required} in {names:?}");
        }

        let slide = zip_entry_text(&bytes, "ppt/slides/slide1.xml");
        assert!(slide.contains("<p:pic>"), "missing slide raster image element");
        assert!(slide.contains("txBox=\"1\""), "missing editable text frame");
        assert!(slide.contains("Widget"), "missing extracted page text in slide");

        let dir = std::env::temp_dir().join("acroforge-export-office-pptx-test");
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("deck.pptx");
        document_pptx(&session, "Deck", &out).unwrap();
        assert!(std::fs::read(&out).unwrap().len() > 500);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
