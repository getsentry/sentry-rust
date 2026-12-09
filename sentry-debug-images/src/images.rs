use std::env;

use sentry_core::protocol::{DebugImage, SymbolicDebugImage};
use sentry_core::types::{CodeId, DebugId, Uuid};

use findshlibs::{SharedLibrary, SharedLibraryId, TargetSharedLibrary, TARGET_SUPPORTED};

const UUID_SIZE: usize = 16;

/// Converts an ELF object identifier into a `DebugId`.
///
/// The identifier data is first truncated or extended to match 16 byte size of
/// Uuids. If the data is declared in little endian, the first three Uuid fields
/// are flipped to match the big endian expected by the breakpad processor.
///
/// The `DebugId::appendix` field is always `0` for ELF.
fn debug_id_from_build_id(build_id: &[u8]) -> Option<DebugId> {
    let mut data = [0u8; UUID_SIZE];
    let len = build_id.len().min(UUID_SIZE);
    data[0..len].copy_from_slice(&build_id[0..len]);

    #[cfg(target_endian = "little")]
    {
        // The ELF file targets a little endian architecture. Convert to
        // network byte order (big endian) to match the Breakpad processor's
        // expectations. For big endian object files, this is not needed.
        data[0..4].reverse(); // uuid field 1
        data[4..6].reverse(); // uuid field 2
        data[6..8].reverse(); // uuid field 3
    }

    Uuid::from_slice(&data).map(DebugId::from_uuid).ok()
}

/// Returns the size of `shlib` in memory, measured from the `image_addr` that
/// [`debug_images`] reports for it.
///
/// On Windows, `image_addr` is the module base. [`SharedLibrary::len`] is measured
/// from the first code section instead ([findshlibs source]), but `SizeOfImage` is
/// measured from the module base ([PE format]).
///
/// [`SharedLibrary::len`]: findshlibs::SharedLibrary::len
/// [findshlibs source]: https://github.com/gimli-rs/findshlibs/blob/0.10.2/src/lib.rs#L409-L423
/// [PE format]: https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#optional-header-windows-specific-fields-image-only
fn image_size(shlib: &TargetSharedLibrary) -> u64 {
    #[cfg(windows)]
    if let Some(SharedLibraryId::PeSignature(_, size_of_image)) = shlib.id() {
        return size_of_image.into();
    }
    shlib.len() as u64
}

/// Returns the list of loaded libraries/images.
pub fn debug_images() -> Vec<DebugImage> {
    let mut images = vec![];
    if !TARGET_SUPPORTED {
        return images;
    }

    TargetSharedLibrary::each(|shlib| {
        let maybe_debug_id = shlib.debug_id().and_then(|id| match id {
            SharedLibraryId::Uuid(bytes) => Some(DebugId::from_uuid(Uuid::from_bytes(bytes))),
            SharedLibraryId::GnuBuildId(ref id) => debug_id_from_build_id(id),
            SharedLibraryId::PdbSignature(guid, age) => DebugId::from_guid_age(&guid, age).ok(),
            _ => None,
        });

        let debug_id = match maybe_debug_id {
            Some(debug_id) => debug_id,
            None => return,
        };

        let mut name = shlib.name().to_string_lossy().to_string();
        if name.is_empty() {
            name = env::current_exe()
                .map(|x| x.display().to_string())
                .unwrap_or_else(|_| "<main>".to_string());
        }

        let code_id = shlib.id().map(|id| CodeId::new(id.to_string()));
        let debug_name = shlib.debug_name().map(|n| n.to_string_lossy().to_string());

        // For windows, the `virtual_memory_bias` actually returns the real
        // `module_base`, which is the address that sentry uses for symbolication.
        // Going via the segments means that the `image_addr` would be offset in
        // a way that symbolication yields wrong results.
        let (image_addr, image_vmaddr) = if cfg!(windows) {
            (shlib.virtual_memory_bias().0.into(), 0.into())
        } else {
            (
                shlib.actual_load_addr().0.into(),
                shlib.stated_load_addr().0.into(),
            )
        };

        images.push(
            SymbolicDebugImage {
                id: debug_id,
                name,
                arch: None,
                image_addr,
                image_size: image_size(shlib),
                image_vmaddr,
                code_id,
                debug_file: debug_name,
            }
            .into(),
        );
    });

    images
}

#[cfg(all(test, windows))]
mod tests {
    use sentry_core::protocol::DebugImage;

    // The MSVC linker merges every `.text$<suffix>` section into `.text`, sorted by
    // suffix, so this function is at the end of the code. See "Grouped Sections" in
    // https://learn.microsoft.com/en-us/windows/win32/debug/pe-format#grouped-sections-object-only
    //
    // SAFETY: `link_section` is unsafe because the compiler cannot check that the
    // section suits the item, for example that it is executable. The function is
    // never called, only its address is taken, and `.text$zzz` is merged into the
    // executable `.text` section anyway.
    #[expect(unsafe_code, reason = "`link_section` is needed to place the function")]
    #[inline(never)]
    #[unsafe(link_section = ".text$zzz")]
    fn function_at_end_of_code() {}

    #[test]
    fn image_contains_end_of_code() {
        let addr = function_at_end_of_code as *const () as u64;
        assert!(super::debug_images().into_iter().any(|image| match image {
            DebugImage::Symbolic(image) => {
                (image.image_addr.0..image.image_addr.0 + image.image_size).contains(&addr)
            }
            _ => false,
        }));
    }
}
