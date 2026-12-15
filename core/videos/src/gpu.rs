//! The upstream linear-light compositor with per-frame CPU fallback.
use filmcraft_engine::{
    export::FrameRenderer,
    project::{ItemId, Project},
    render::{Image, RenderOptions, SourceProvider},
    time::Tick,
};
struct Renderer(filmcraft_gpu::ExportRenderer);
impl FrameRenderer for Renderer {
    fn render(
        &mut self,
        p: &Project,
        s: ItemId,
        t: Tick,
        o: RenderOptions,
        source: &dyn SourceProvider,
    ) -> Option<Image> {
        self.0.render(p, s, t, o, source)
    }
}
fn factory() -> Option<Box<dyn FrameRenderer>> {
    filmcraft_gpu::ExportRenderer::new().map(|r| Box::new(Renderer(r)) as Box<dyn FrameRenderer>)
}
pub fn register() {
    filmcraft_engine::export::register_frame_renderer(factory);
}
