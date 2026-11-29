use super::Answer;

#[derive(Clone, Copy)]
pub(super) struct Relocation {
    pub offset: usize,
    pub target: usize,
    pub conditional: bool,
}

pub(super) fn apply(
    code: &mut [u8],
    #[allow(unused_mut)] mut sites: Vec<Relocation>,
    patch: impl Fn(&mut [u8], Relocation) -> Answer<()> + Sync,
) -> Answer<()> {
    #[cfg(not(target_family = "wasm"))]
    {
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(8)
            .min(sites.len() / 256);
        if workers > 1 {
            sites.sort_unstable_by_key(|site| site.offset);
            if sites
                .windows(2)
                .any(|pair| pair[0].offset + 4 > pair[1].offset)
            {
                return Err("native branch relocations overlap".into());
            }
            return parallel(code, &sites, &patch, workers);
        }
    }
    apply_region(code, 0, &sites, &patch)
}

fn apply_region(
    code: &mut [u8],
    start: usize,
    sites: &[Relocation],
    patch: &impl Fn(&mut [u8], Relocation) -> Answer<()>,
) -> Answer<()> {
    for &site in sites {
        let offset = site.offset - start;
        patch(&mut code[offset..offset + 4], site)?;
    }
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn parallel(
    code: &mut [u8],
    sites: &[Relocation],
    patch: &(impl Fn(&mut [u8], Relocation) -> Answer<()> + Sync),
    workers: usize,
) -> Answer<()> {
    std::thread::scope(|scope| {
        let mut code = code;
        let mut start = 0;
        let mut handles = Vec::with_capacity(workers);
        for batch in sites.chunks(sites.len().div_ceil(workers)) {
            let end = batch.last().expect("nonempty relocation batch").offset + 4;
            let (bytes, rest) = code.split_at_mut(end - start);
            let task = move || apply_region(bytes, start, batch, patch);
            let handle = std::thread::Builder::new()
                .spawn_scoped(scope, task)
                .map_err(|error| format!("could not start a relocation worker: {error}"))?;
            handles.push(handle);
            start = end;
            code = rest;
        }
        for worker in handles {
            worker.join().map_err(|_| "relocation worker panicked")??;
        }
        Ok(())
    })
}
