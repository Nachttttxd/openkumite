//! Converted PlayStation skins drawn by the common skinned renderer.
use super::{load::assets, norm, Context, Path, Renderer, Result, SkinVertex, SkinnedModel, Title};
use crate::games::bloody_roar::present::br1_fighter::{self, Chains, Rig};
use anyhow::{anyhow, ensure};
use glam::Mat4;
use kumite_game::{
    bloody_roar::{
        assets::Assets,
        fight::{fight_data, version},
        formats::{br1_anm, gltf_model::ModelData},
    },
    crossover::psx::Guest,
};
use std::cell::RefCell;

struct Imported {
    rigs: [Rig; 2],
    chains: RefCell<[Chains; 2]>,
    chr: u8,
}
pub(super) struct Body {
    forms: [Vec<SkinnedModel>; 2],
    imported: Option<Imported>,
}
fn upload(r: &Renderer, m: &ModelData) -> Result<Vec<SkinnedModel>> {
    // BR2 shares each wrist between two hand meshes. The converted
    // alternate group gets a separate palette slot to hide just one mesh.
    let joint = |j: u32| match j {
        0x10d => m.joints.len() as u16,
        0x110 => m.joints.len() as u16 + 1,
        _ => (j & 255) as u16,
    };
    let vertices: Vec<_> = m.vertices.iter().map(|v| SkinVertex { pos: v.pos, normal: v.normal, uv: v.uv, joints: v.joints.map(joint), weights: v.weights, look: [0.; 4] }).collect();
    let textures: Vec<_> = m.images.iter().map(|i| r.texture(i.width, i.height, &i.rgba)).collect();
    let white = r.texture(1, 1, &[255; 4]);
    let mut parts = Vec::new();
    let mut shadow = Vec::new();
    for prim in m.prims.iter().filter(|p| !p.hidden) {
        let indices = &m.indices[prim.first_index as usize..][..prim.count as usize];
        let Some(&first) = indices.iter().min() else { continue };
        let last = indices.iter().max().copied().unwrap_or(first);
        let local: Vec<_> = indices.iter().map(|i| i - first).collect();
        let tex = prim.texture.and_then(|i| textures.get(i)).unwrap_or(&white);
        parts.push(r.skinned(&vertices[first as usize..=last as usize], &local, local.len(), [local.len(); 2], tex.clone()));
        shadow.extend_from_slice(indices);
    }
    let first = parts.first_mut().context("empty PlayStation fighter skin")?;
    r.set_shadow(first, &vertices, &shadow);
    Ok(parts)
}
impl Body {
    pub fn load(r: &Renderer, root: &Path, game: Title, spec: &str) -> Result<(Self, Guest, String)> {
        let dir = assets(root, game);
        let manifest: serde_json::Value = serde_json::from_slice(&kumite_fs::read(&dir.join("manifest.json"))?)?;
        let (who, slot) = spec.split_once(':').unwrap_or((spec, "1"));
        let slot = slot.parse::<u8>().context("PlayStation costume number")?;
        let list = if game == Title::Br1 { "fighters" } else { "characters" };
        let f =
            manifest[list].as_array().into_iter().flatten().find(|f| ["name", "code"].iter().any(|&k| f[k].as_str().is_some_and(|s| norm(s) == norm(who)))).context("unknown PlayStation fighter")?;
        let code = f["code"].as_str().context("missing PlayStation fighter code")?;
        ensure!(slot > 0 && f["costumes"].get(usize::from(slot - 1)).is_some(), "unknown costume {slot} for {code}");
        let mounted = |path: std::path::PathBuf| {
            #[cfg(target_arch = "wasm32")]
            {
                Assets::new(format!("{}/", path.display()))
            }
            #[cfg(not(target_arch = "wasm32"))]
            {
                Assets::new(path)
            }
        };
        let br1 = (game == Title::Br1).then(|| mounted(dir));
        let partner = if code == "ALI" { "YUG" } else { "ALI" };
        let base = mounted(assets(root, Title::Br2));
        let mut load = std::pin::pin!(fight_data::load_match_with(&base, br1.as_ref(), [code, partner], [slot - 1, 1], "ST0", false, version::SIM_VERSION));
        // Cross-fight uses the mounted pack reader. It must never block the browser event loop on a pending future.
        let std::task::Poll::Ready(data) = std::future::Future::poll(load.as_mut(), &mut std::task::Context::from_waker(std::task::Waker::noop())) else { anyhow::bail!("match data is not mounted") };
        let data = data.map_err(|e| anyhow!(e))?;
        let models = &data.fighters[0].models;
        let forms = [upload(r, &models[0])?, upload(r, &models[1])?];
        let imported = data.br1_res(0).map(|res| {
            let chr = br1_anm::CHARACTERS.iter().position(|c| *c == res.code).unwrap_or(0) as u8;
            Imported { rigs: models.each_ref().map(Rig::new), chains: RefCell::new([0, 1].map(|k| Chains::new(res, k, chr))), chr }
        });
        Ok((Self { forms, imported }, Guest::new(game, data)?, f["name"].as_str().unwrap_or(code).to_uppercase()))
    }
    pub fn draw(&self, r: &Renderer, g: &Guest, paired: Option<&[Mat4]>) -> Vec<&SkinnedModel> {
        let form = g.form();
        let m = g.model();
        let face = &g.sim.fighters[0];
        let mut hidden = 0;
        let mut bones: Vec<_> = if let (Some(b), Some(core), Some(res)) = (&self.imported, &g.sim.br1, g.data.br1_res(0)) {
            let mut chains = b.chains.borrow_mut();
            let c = &mut chains[form];
            let frame = g.sim.frame;
            match c.last {
                Some((last, _)) if last <= frame && frame - last <= 4 => {
                    for _ in last..frame {
                        c.step(&core.fs[0]);
                    }
                }
                _ => {
                    *c = Chains::new(res, form, b.chr);
                    c.step(&core.fs[0]);
                }
            }
            c.last = Some((frame, 0));
            let (skin, mask) = br1_fighter::joints(m, &b.rigs[form], &core.fs[0], c);
            hidden = mask;
            let xf = g.transform();
            skin.into_iter().map(|b| xf * b).collect()
        } else {
            let h = face.hand_hide[form];
            if h[0] != 0 {
                hidden |= 1 << 13;
            }
            if h[1] != 0 {
                hidden |= 1 << 16;
            }
            g.world_pose().iter().zip(&m.inverse_bind).map(|(p, b)| *p * *b).collect()
        };
        for (i, bone) in bones.iter_mut().enumerate() {
            if let Some(p) = paired.and_then(|p| p.get(i)) {
                *bone = *p * m.inverse_bind[i];
            }
        }
        if self.imported.is_none() {
            for (slot, wrist) in [13, 16].into_iter().enumerate() {
                let pose = bones.get(wrist).copied().unwrap_or(Mat4::ZERO);
                bones.push(if face.hand_hide[form][slot + 2] != 0 { Mat4::ZERO } else { pose });
            }
        }
        for (i, bone) in bones.iter_mut().enumerate() {
            if i < 32 && hidden & (1 << i) != 0 {
                *bone = Mat4::ZERO;
            }
        }
        self.forms[form]
            .iter()
            .inspect(|m| {
                r.update_bones(m, &bones);
            })
            .collect()
    }
}
