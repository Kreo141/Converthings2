use crate::atomic::AtomicOutput;
use crate::cancel::CancellationController;
use crate::convert::{ConvertContext, ConvertResult, Converter};
use crate::error::{ConvertError, Result};
use crate::format::Format;
use crate::graph::ConversionRoute;
use crate::options::QualityPreset;
use serde_json::{Map, Number, Value};
use std::collections::BTreeSet;
use std::io::{BufWriter, Write};

pub struct DataConverter;

impl Converter for DataConverter {
    fn convert(&self, ctx: &ConvertContext) -> Result<ConvertResult> {
        CancellationController::global().check()?;

        let (source, target) = match &ctx.route {
            ConversionRoute::DataToData { source, target } => (*source, *target),
            other => {
                return Err(ConvertError::failed(
                    "data converter",
                    format!("unexpected route: {other:?}"),
                ));
            }
        };

        let input_path = ctx.primary_input();
        let raw = std::fs::read_to_string(input_path)
            .map_err(|e| ConvertError::io(format!("reading {}", input_path.display()), e))?;

        ctx.report_progress(0.25);

        let value = parse_value(&raw, source, input_path)?;
        CancellationController::global().check()?;
        ctx.report_progress(0.6);

        let mut atomic = AtomicOutput::new(
            ctx.output.clone(),
            ctx.options.conflict,
            Some(target.extension()),
        )?;

        write_value(&value, target, atomic.as_file_mut(), ctx.options.quality)?;
        let dest = atomic.commit()?;
        let bytes_out = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
        ctx.report_progress(1.0);

        Ok(ConvertResult {
            outputs: vec![dest],
            bytes_in: ctx.inspection.file_size,
            bytes_out,
            route_description: ctx.route.description(),
            fast_path: false,
            hwaccel_used: None,
            warnings: Vec::new(),
        })
    }
}

fn parse_value(raw: &str, source: Format, path: &std::path::Path) -> Result<Value> {
    match source {
        Format::Json => serde_json::from_str(raw).map_err(|e| ConvertError::InvalidInput {
            path: path.to_path_buf(),
            reason: format!("invalid JSON: {e}"),
        }),
        Format::Yaml => {
            let yaml_val: serde_yaml_ng::Value =
                serde_yaml_ng::from_str(raw).map_err(|e| ConvertError::InvalidInput {
                    path: path.to_path_buf(),
                    reason: format!("invalid YAML: {e}"),
                })?;
            serde_json::to_value(yaml_val)
                .map_err(|e| ConvertError::failed("normalizing YAML value", e.to_string()))
        }
        Format::Toml => {
            let toml_val: toml::Value =
                toml::from_str(raw).map_err(|e| ConvertError::InvalidInput {
                    path: path.to_path_buf(),
                    reason: format!("invalid TOML: {e}"),
                })?;
            serde_json::to_value(toml_val)
                .map_err(|e| ConvertError::failed("normalizing TOML value", e.to_string()))
        }
        Format::Csv => parse_csv_to_json(raw, path),
        other => Err(ConvertError::failed(
            "data parser",
            format!("unsupported structured data format: {other}"),
        )),
    }
}

fn parse_csv_to_json(raw: &str, path: &std::path::Path) -> Result<Value> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .from_reader(raw.as_bytes());

    let headers: Vec<String> = reader
        .headers()
        .map_err(|e| ConvertError::InvalidInput {
            path: path.to_path_buf(),
            reason: format!("invalid CSV headers: {e}"),
        })?
        .iter()
        .map(ToOwned::to_owned)
        .collect();

    let mut rows = Vec::new();
    for record in reader.records() {
        let record = record.map_err(|e| ConvertError::InvalidInput {
            path: path.to_path_buf(),
            reason: format!("invalid CSV row: {e}"),
        })?;
        let mut obj = Map::new();
        for (idx, field) in record.iter().enumerate() {
            let key = headers
                .get(idx)
                .cloned()
                .unwrap_or_else(|| format!("col_{idx}"));
            obj.insert(key, infer_csv_scalar(field));
        }
        rows.push(Value::Object(obj));
    }
    Ok(Value::Array(rows))
}

fn infer_csv_scalar(cell: &str) -> Value {
    let trimmed = cell.trim();
    if trimmed.is_empty() {
        return Value::String(String::new());
    }
    if trimmed.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if trimmed.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if let Ok(i) = trimmed.parse::<i64>() {
        return Value::Number(Number::from(i));
    }
    if let Ok(f) = trimmed.parse::<f64>() {
        if let Some(n) = Number::from_f64(f) {
            return Value::Number(n);
        }
    }
    Value::String(cell.to_string())
}

fn write_value<W: Write>(
    value: &Value,
    target: Format,
    writer: &mut W,
    quality: QualityPreset,
) -> Result<()> {
    let mut bw = BufWriter::new(writer);
    match target {
        Format::Json => {
            if quality == QualityPreset::Fast {
                serde_json::to_writer(&mut bw, value)
                    .map_err(|e| ConvertError::failed("writing compact JSON", e.to_string()))?;
            } else {
                serde_json::to_writer_pretty(&mut bw, value)
                    .map_err(|e| ConvertError::failed("writing pretty JSON", e.to_string()))?;
            }
            bw.write_all(b"\n")
                .map_err(|e| ConvertError::io("writing trailing newline", e))?;
        }
        Format::Yaml => {
            let s = serde_yaml_ng::to_string(value)
                .map_err(|e| ConvertError::failed("serializing YAML", e.to_string()))?;
            bw.write_all(s.as_bytes())
                .map_err(|e| ConvertError::io("writing YAML", e))?;
        }
        Format::Toml => {
            // TOML requires a top-level table/object. If the input is a tabular array (e.g. from CSV),
            // wrap cleanly under `rows = [...]` only if it's an array of objects, otherwise reject cleanly.
            let toml_root = match value {
                Value::Object(_) => value.clone(),
                Value::Array(items) if items.iter().all(Value::is_object) => {
                    let mut m = Map::new();
                    m.insert("rows".to_string(), Value::Array(items.clone()));
                    Value::Object(m)
                }
                _ => {
                    return Err(ConvertError::unsupported(
                        "data",
                        "toml",
                        "TOML requires a top-level table/object (or an array of objects)",
                        &["json", "yaml"],
                    ));
                }
            };
            let s = toml::to_string_pretty(&toml_root).map_err(|e| {
                ConvertError::failed(
                    "serializing TOML (note: TOML does not support null values)",
                    e.to_string(),
                )
            })?;
            bw.write_all(s.as_bytes())
                .map_err(|e| ConvertError::io("writing TOML", e))?;
        }
        Format::Csv => write_json_to_csv(value, &mut bw)?,
        other => {
            return Err(ConvertError::failed(
                "data writer",
                format!("unsupported structured data target: {other}"),
            ));
        }
    }
    bw.flush()
        .map_err(|e| ConvertError::io("flushing structured data output", e))?;
    Ok(())
}

fn write_json_to_csv<W: Write>(value: &Value, writer: &mut W) -> Result<()> {
    // Accept either a top-level array of objects OR a single object with one array-of-objects field
    // (such as TOML's `rows = [...]` wrapper).
    let rows: &[Value] = match value {
        Value::Array(arr) => arr.as_slice(),
        Value::Object(map) if map.len() == 1 => match map.values().next() {
            Some(Value::Array(arr)) => arr.as_slice(),
            _ => {
                return Err(ConvertError::unsupported(
                    "structured_data",
                    "csv",
                    "CSV requires a tabular array of flat objects",
                    &["json", "yaml", "toml"],
                ));
            }
        },
        _ => {
            return Err(ConvertError::unsupported(
                "structured_data",
                "csv",
                "CSV requires a tabular array of flat objects",
                &["json", "yaml", "toml"],
            ));
        }
    };

    if rows.is_empty() {
        return Ok(());
    }

    let mut header_set = BTreeSet::new();
    for row in rows {
        let Some(obj) = row.as_object() else {
            return Err(ConvertError::unsupported(
                "structured_data",
                "csv",
                "all CSV rows must be objects (key-value records)",
                &["json", "yaml"],
            ));
        };
        for (k, v) in obj {
            if v.is_object() || v.is_array() {
                return Err(ConvertError::unsupported(
                    "structured_data",
                    "csv",
                    format!("nested field `{k}` cannot be losslessly represented in flat CSV"),
                    &["json", "yaml", "toml"],
                ));
            }
            header_set.insert(k.clone());
        }
    }

    let headers: Vec<String> = header_set.into_iter().collect();
    let mut wtr = csv::Writer::from_writer(writer);
    wtr.write_record(&headers)
        .map_err(|e| ConvertError::failed("writing CSV headers", e.to_string()))?;

    for row in rows {
        let obj = row.as_object().expect("validated object row");
        let fields: Vec<String> = headers
            .iter()
            .map(|h| match obj.get(h) {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) => s.clone(),
                Some(Value::Bool(b)) => b.to_string(),
                Some(Value::Number(n)) => n.to_string(),
                Some(_) => String::new(),
            })
            .collect();
        wtr.write_record(&fields)
            .map_err(|e| ConvertError::failed("writing CSV row", e.to_string()))?;
    }
    wtr.flush()
        .map_err(|e| ConvertError::io("flushing CSV output", e))?;
    Ok(())
}
