//! Planar reflections share the animated models, but have independent colour,
//! depth and camera uniforms. A reused, bounded target avoids frame allocations.
use super::*;

pub(super) struct Target {
    texture: wgpu::Texture,
    depth: wgpu::TextureView,
    pub(super) group: wgpu::BindGroup,
    globals: wgpu::Buffer,
    globals_group: wgpu::BindGroup,
    pipes: Pipes,
}

impl Renderer {
    pub(super) fn reflect(&mut self, cam: &Camera, globals: &Globals, statics: MeshList<StaticMesh>, models: &[&SkinnedModel]) {
        let floor = cam.reflection.filter(|f| f.is_finite());
        let old = self.reflection.take();
        self.reflection = floor.and_then(|y| self.capture_planar(cam, globals, statics, models, Capture { plane: Vec4::new(0.0, 1.0, 0.0, -y), mirror: true, limit: 1024.0 }, old));
        let old = self.refraction.take();
        self.refraction =
            floor.filter(|_| cam.refraction).and_then(|y| self.capture_planar(cam, globals, statics, models, Capture { plane: Vec4::new(0.0, -1.0, 0.0, y), mirror: false, limit: 1024.0 }, old));
        let mut planes = Vec::new();
        for p in statics.iter().filter_map(|m| m.mirror_plane) {
            if !planes.iter().any(|q: &Vec4| (*q - p).abs().max_element() < 0.01) {
                planes.push(p);
            }
        }
        // Four 512px targets bound both GPU memory and scene resubmission.
        // Coplanar authored panes share one capture.
        planes.sort_by(|a, b| a.dot(cam.eye.extend(1.0)).abs().total_cmp(&b.dot(cam.eye.extend(1.0)).abs()));
        planes.truncate(4);
        let mut old = std::mem::take(&mut self.mirrors);
        for original in planes {
            let plane = if original.dot(cam.eye.extend(1.0)) < 0.0 { -original } else { original };
            if let Some(target) = self.capture_planar(cam, globals, statics, models, Capture { plane, mirror: true, limit: 512.0 }, old.pop().map(|(_, t)| t)) {
                self.mirrors.push((original, target));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_planar(&self, cam: &Camera, globals: &Globals, statics: MeshList<StaticMesh>, models: &[&SkinnedModel], capture: Capture, mut saved: Option<Target>) -> Option<Target> {
        let scale = (capture.limit / self.config.width.max(self.config.height) as f32).min(1.0);
        let width = (self.config.width as f32 * scale).round().max(1.0) as u32;
        let height = (self.config.height as f32 * scale).round().max(1.0) as u32;
        let format = if cam.gamma { self.gamma_format } else { self.frame_format };
        if saved.as_ref().is_none_or(|t| t.texture.width() != width || t.texture.height() != height || t.texture.format() != format) {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("planar reflection"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let group = self.bind(&texture.create_view(&Default::default()), &self.sampler_clamped[1]);
            let config = wgpu::SurfaceConfiguration { width, height, ..self.config.clone() };
            let depth = make_depth(&self.device, &config);
            let buffer = self.buffer(bytemuck::bytes_of(globals), wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST);
            let globals_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("reflection camera"),
                layout: &self.globals_layout,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: buffer.as_entire_binding() }],
            });
            saved = Some(Target { texture, depth, group, globals: buffer, globals_group, pipes: (self.make_pipes)(format, 1) });
        }
        let target = saved.as_ref()?;
        let n = capture.plane.truncate();
        let mirror = Mat4::from_cols((Vec3::X - 2.0 * n.x * n).extend(0.0), (Vec3::Y - 2.0 * n.y * n).extend(0.0), (Vec3::Z - 2.0 * n.z * n).extend(0.0), (-2.0 * capture.plane.w * n).extend(1.0));
        let mut g = *globals;
        if capture.mirror {
            g.view_proj = (Mat4::from_cols_array_2d(&g.view_proj) * mirror).to_cols_array_2d();
        }
        g.reflection_clip = capture.plane.to_array();
        // Geometry is reflected only for projection; its normals and light
        // sources stay in the original world so the reflection keeps its light.
        self.queue.write_buffer(&target.globals, 0, bytemuck::bytes_of(&g));
        let view = target.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("reflected scene"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: depth_format(&self.device).has_stencil_aspect().then_some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Discard }),
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &target.globals_group, &[]);
            pass.set_pipeline(&target.pipes.static_pipeline);
            for m in statics.iter().filter(|m| m.blend == 0) {
                pass.set_bind_group(1, m.texture.group(1), &[]);
                pass.set_vertex_buffer(0, m.vbuf.slice(..));
                pass.set_index_buffer(m.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..m.count, 0, 0..1);
            }
            for layer in 0..7 {
                pass.set_pipeline(if layer == 0 { &target.pipes.skinned_pipeline } else { &target.pipes.skinned_blend_pipelines[layer - 1] });
                for m in models {
                    let bounds = [0, m.blend_from, m.layers[0], m.layers[1], m.count];
                    let i = if layer == 0 { 0 } else { 1 + (layer - 1) / 2 };
                    if bounds[i] == bounds[i + 1] {
                        continue;
                    }
                    pass.set_bind_group(1, m.texture.group(1), &[]);
                    pass.set_bind_group(2, &m.bones_group, &[]);
                    pass.set_vertex_buffer(0, m.vbuf.slice(..));
                    pass.set_index_buffer(m.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(bounds[i]..bounds[i + 1], 0, 0..1);
                }
            }
        }
        self.queue.submit([enc.finish()]);
        saved
    }
}

struct Capture {
    plane: Vec4,
    mirror: bool,
    limit: f32,
}
