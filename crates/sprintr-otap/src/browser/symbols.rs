// SPDX-License-Identifier: Apache-2.0
//! Offline lookup: recorded ranges belong to a GUID, symbols to a build ID.

use super::recording::Recording;
use addr2line::Loader;
use object::{Object, read::ReadCache};
use serde::Serialize;
use serde_json::Value;
use sprintr_prototype::symbols::ModuleMap;
use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs::File,
    io,
    path::{Path, PathBuf},
};

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

pub(super) fn caller_pcs(encoded: &Value) -> io::Result<Vec<u64>> {
    let bytes = hex::decode(
        encoded
            .as_str()
            .ok_or_else(|| invalid("missing stack bytes"))?,
    )
    .map_err(invalid)?;
    serde_cbor::from_slice(&bytes).map_err(invalid)
}

fn build_id(path: &Path) -> io::Result<String> {
    let data = ReadCache::new(File::open(path)?);
    let object = object::File::parse(&data).map_err(invalid)?;
    object
        .mach_uuid()
        .map_err(invalid)?
        .map(hex::encode)
        .or(object.build_id().map_err(invalid)?.map(hex::encode))
        .filter(|s| s.bytes().any(|b| b != b'0'))
        .ok_or_else(|| invalid("artifact has no Mach-O UUID or ELF build ID"))
}

#[derive(Clone, Serialize)]
pub(super) struct Frame {
    label: String,
    full: String,
}

// Keep the owner: a stack of three different `spawn` or `poll` calls should
// not present them as the same frame. The tooltip retains the full signature.
fn compact(name: &str) -> String {
    let leaf = sprintr_prototype::symbols::short_function(name);
    let stem = name
        .trim_start_matches('<')
        .split(['<', ' '])
        .next()
        .unwrap_or("")
        .trim_end_matches("::");
    let mut parts = stem.rsplit("::");
    let last = parts.next();
    let owner = if last == Some(leaf) {
        parts.next()
    } else {
        last
    };
    match owner.map(|s| s.trim_end_matches('>')) {
        Some(owner) if !owner.is_empty() => format!("{owner}::{leaf}"),
        _ => leaf.to_owned(),
    }
}

fn resolve(loader: &Loader, linked: u64) -> io::Result<Option<Frame>> {
    let mut frames = loader.find_frames(linked).map_err(invalid)?;
    let symbol = || {
        loader.find_symbol_info(linked).map(|s| {
            let name = s.name();
            // Mach-O's external symbol prefix precedes the Rust/C++ mangling.
            let name = if name.starts_with("__R") || name.starts_with("__Z") {
                &name[1..]
            } else {
                name
            };
            let name = addr2line::demangle_auto(name.into(), None).into_owned();
            Frame {
                label: compact(&name),
                full: format!("{name} + {:#x} (symbol table)", linked - s.address()),
            }
        })
    };
    let mut label = None;
    let mut lines = Vec::new();
    while let Some(frame) = frames.next().map_err(invalid)? {
        let name = frame
            .function
            .as_ref()
            .map(|n| n.demangle().map(|s| s.into_owned()))
            .transpose()
            .map_err(invalid)?;
        let file = frame
            .location
            .and_then(|loc| Some(format!("{}:{}", loc.file?, loc.line?)));
        if name.is_none() && file.is_none() {
            continue;
        }
        let frame = name
            .map(|n| Frame {
                label: compact(&n),
                full: n,
            })
            .or_else(symbol)
            .unwrap_or_else(|| Frame {
                label: "<unknown function>".into(),
                full: "<unknown function>".into(),
            });
        label.get_or_insert_with(|| match &file {
            Some(file) => format!(
                "{} · {}",
                frame.label,
                file.rsplit(['/', '\\']).next().unwrap_or(file)
            ),
            None => frame.label,
        });
        lines.push(match file {
            Some(file) => format!("{} ({file})", frame.full),
            None => frame.full,
        });
    }
    if let Some(label) = label {
        Ok(Some(Frame {
            label,
            full: lines.join("\n"),
        }))
    } else {
        Ok(symbol())
    }
}

#[derive(Default)]
pub(super) struct SymbolCache {
    maps: BTreeMap<String, ModuleMap>,
    // Different processes (and different ASLR slides) may share an artifact.
    by_build: BTreeMap<String, BTreeMap<u64, Option<Frame>>>,
}

impl SymbolCache {
    pub fn describe(&self, guid: &str, pc: u64) -> Frame {
        let unresolved = |reason: &str| Frame {
            label: format!("{pc:#x} · unresolved"),
            full: format!("{pc:#x} — {reason}"),
        };
        let Some(map) = self.maps.get(guid) else {
            return unresolved("no module map recorded for this execution");
        };
        let Some((module, linked)) = map.locate(pc) else {
            return unresolved("outside the recorded executable ranges");
        };
        let id = module.debug_id.as_deref().unwrap_or("<no build ID>");
        let identity = format!("{} [{id}] @ {linked:#x}; recorded PC {pc:#x}", module.path);
        if let Some(Some(frame)) = self.by_build.get(id).and_then(|v| v.get(&linked)) {
            return Frame {
                label: frame.label.clone(),
                full: format!("{}\n{identity}", frame.full),
            };
        }
        let image = module
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&module.path);
        let reason = if self.by_build.contains_key(id) {
            "no symbol at this address"
        } else {
            "no matching symbol artifact supplied"
        };
        Frame {
            label: format!("{image} @ {linked:#x}"),
            full: format!("{identity} — {reason}"),
        }
    }
}

impl Recording {
    pub(super) async fn load_symbols(&mut self, paths: &[PathBuf]) -> io::Result<()> {
        let guids = self
            .rows("SELECT DISTINCT source_name,guid FROM records", vec![])
            .await?;
        for row in &guids {
            // These GUIDs were validated when indexing the recording.
            let guid = row["guid"]
                .as_str()
                .ok_or_else(|| invalid("missing execution GUID"))?;
            let input = self
                .inputs
                .iter()
                .find(|input| row["source_name"] == input.name)
                .ok_or_else(|| invalid("unknown recording for execution module map"))?;
            let path = input.root.join(format!("modules-{guid}.json"));
            match File::open(&path) {
                Ok(file) => {
                    let map = ModuleMap::from_reader(io::BufReader::new(file))
                        .map_err(|e| invalid(format!("{}: {e}", path.display())))?;
                    if let Some(prior) = self.symbols.maps.get(guid) {
                        if serde_json::to_value(prior).map_err(invalid)?
                            != serde_json::to_value(&map).map_err(invalid)?
                        {
                            return Err(invalid(format!(
                                "conflicting module maps for execution {guid}"
                            )));
                        }
                    } else {
                        self.symbols.maps.insert(guid.into(), map);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        // Select symbol images only from operator-supplied paths. Image paths
        // in the recording are labels, never instructions to read files.
        let mut loaders = BTreeMap::new();
        if !paths.is_empty() && self.symbols.maps.is_empty() {
            return Err(invalid(
                "this recording has no execution module map; capture it again to use --symbols",
            ));
        }
        for path in paths {
            let id = build_id(path).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
            if !self
                .symbols
                .maps
                .values()
                .any(|map| map.modules.iter().any(|m| m.debug_id.as_ref() == Some(&id)))
            {
                return Err(invalid(format!(
                    "{}: build ID {id} does not match any recorded module map",
                    path.display()
                )));
            }

            let loader =
                Loader::new(path).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
            if build_id(path)? != id {
                return Err(invalid("symbol artifact changed while opening it"));
            }
            if loaders.insert(id.clone(), loader).is_some() {
                return Err(invalid(format!("multiple artifacts for build ID {id}")));
            }
            self.symbols.by_build.insert(id, BTreeMap::new());
        }
        if loaders.is_empty() {
            return Ok(());
        }
        // Resolve once per linked PC, outside the capture path and before
        // serving. The large DWARF readers are dropped after building the cache.
        for (guid, map) in &self.symbols.maps {
            let mut cursor = 0i64;
            loop {
                let rows=self.rows("SELECT id,encode(raw,'hex') AS cbor FROM graph_stack_ids WHERE guid=$1 AND id>$2 ORDER BY id LIMIT 256",vec![guid.clone().into(),cursor.into()]).await?;
                for row in &rows {
                    for pc in caller_pcs(&row["cbor"])? {
                        let Some((m, linked)) = map.locate(pc) else {
                            continue;
                        };
                        let Some(id) = &m.debug_id else { continue };
                        if let Some(loader) = loaders.get(id)
                            && let Entry::Vacant(slot) = self
                                .symbols
                                .by_build
                                .get_mut(id)
                                .expect("loaded build")
                                .entry(linked)
                        {
                            slot.insert(resolve(loader, linked)?);
                        }
                    }
                    cursor = row["id"]
                        .as_i64()
                        .ok_or_else(|| invalid("missing stack ID"))?;
                }
                if rows.len() < 256 {
                    break;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn identical_return_pcs_use_their_own_execution_and_verified_build() {
        let map = |build: &str| {
            let body = serde_json::json!({"modules":[{"path":"pond","debug_id":build,
                "segments":[{"loaded":4096,"linked":256,"size":64}]}]});
            ModuleMap::from_reader(Cursor::new(body.to_string())).unwrap()
        };
        let mut symbols = SymbolCache::default();
        symbols.maps.insert("first".into(), map("AA"));
        symbols.maps.insert("second".into(), map("bb"));
        symbols.by_build.entry("aa".into()).or_default().insert(
            256,
            Some(Frame {
                label: "read".into(),
                full: "engine::read".into(),
            }),
        );
        assert_eq!(symbols.describe("first", 4097).label, "read");
        assert!(
            symbols
                .describe("second", 4097)
                .full
                .contains("no matching symbol artifact")
        );
        assert!(
            symbols
                .describe("first", 4096)
                .full
                .contains("outside the recorded")
        );
        assert!(symbols.describe("old", 4097).full.contains("no module map"));
    }
}
