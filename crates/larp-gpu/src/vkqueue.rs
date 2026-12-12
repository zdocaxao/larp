//! How many queues the driver offers in the Vulkan queue family behind a
//! D3D12 queue, where the D3D12 device is vkd3d-proton's (Wine or Proton).
//!
//! vkd3d-proton gives its Vulkan instance, physical device and each D3D12
//! queue's queue family through `ID3D12DXVKInteropDevice`
//! (`include/vkd3d_device_vkd3d_ext.idl`); the family's properties come from
//! `vkGetPhysicalDeviceQueueFamilyProperties`, called through the Vulkan
//! module vkd3d-proton made the instance with. A native D3D12 driver has no
//! such interface, so there the count is not known.
//!
//! With the `single_queue` option in `VKD3D_CONFIG`, vkd3d-proton makes one
//! queue per family whatever the driver offers (`libs/vkd3d/device.c`,
//! `vkd3d_select_queues`), so the count in use is 1.

use std::ffi::c_void;

use windows::Win32::Graphics::Direct3D12::{ID3D12CommandQueue, ID3D12Device};
use windows::core::{GUID, HRESULT, Interface};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

/// `ID3D12DXVKInteropDevice`.
const IID_DXVK_INTEROP_DEVICE: GUID = GUID::from_u128(0x39da4e09_bd1c_4198_9fae_86bbe3be41fd);

/// `ID3D12DXVKInteropDevice`'s methods up to `GetVulkanQueueInfo`, in the
/// IDL's order after `IUnknown`'s three.
#[repr(C)]
struct InteropVtbl {
    _query_interface: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    _get_dxgi_adapter: usize,
    _get_instance_extensions: usize,
    _get_device_extensions: usize,
    _get_device_features: usize,
    get_vulkan_handles: unsafe extern "system" fn(
        this: *mut c_void,
        instance: *mut *mut c_void,
        physical_device: *mut *mut c_void,
        device: *mut *mut c_void,
    ) -> HRESULT,
    get_vulkan_queue_info: unsafe extern "system" fn(
        this: *mut c_void,
        queue: *mut c_void,
        vk_queue: *mut *mut c_void,
        family: *mut u32,
    ) -> HRESULT,
}
/// Nine method pointers; `Release`, `GetVulkanHandles` and
/// `GetVulkanQueueInfo` are the third, eighth and ninth.
const _: () = assert!(size_of::<InteropVtbl>() == 9 * size_of::<*const c_void>());
const _: () = assert!(std::mem::offset_of!(InteropVtbl, release) == 2 * size_of::<*const c_void>());
const _: () = assert!(
    std::mem::offset_of!(InteropVtbl, get_vulkan_handles) == 7 * size_of::<*const c_void>()
);
const _: () = assert!(
    std::mem::offset_of!(InteropVtbl, get_vulkan_queue_info) == 8 * size_of::<*const c_void>()
);

/// `VkQueueFamilyProperties`: flags, queue count, timestamp bits and the
/// minimum image transfer granularity (a `VkExtent3D`).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct QueueFamilyProperties {
    queue_flags: u32,
    queue_count: u32,
    timestamp_valid_bits: u32,
    min_image_transfer_granularity: [u32; 3],
}
const _: () = assert!(size_of::<QueueFamilyProperties>() == 24);
const _: () = assert!(std::mem::offset_of!(QueueFamilyProperties, queue_count) == 4);

type GetInstanceProcAddr =
    unsafe extern "system" fn(instance: *mut c_void, name: *const u8) -> *const c_void;
type GetQueueFamilyProperties = unsafe extern "system" fn(
    physical_device: *mut c_void,
    count: *mut u32,
    properties: *mut QueueFamilyProperties,
);

/// The interface, released when dropped.
struct Interop(*mut c_void);

impl Interop {
    fn vtbl(&self) -> &InteropVtbl {
        // SAFETY: a live COM interface: its first word points at its vtable,
        // which lives as long as the object.
        unsafe { &**(self.0 as *const *const InteropVtbl) }
    }
}

impl Drop for Interop {
    fn drop(&mut self) {
        // SAFETY: `Interop` owns the one reference `QueryInterface` gave.
        unsafe { (self.vtbl().release)(self.0) };
    }
}

/// Where a graphics queue count comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CountFrom {
    /// The driver's `queueCount` for the queue family.
    Driver,
    /// vkd3d-proton's `single_queue` option, which makes one queue.
    SingleQueue,
}

impl CountFrom {
    /// The source as a log line names it.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Driver => "the Vulkan driver",
            Self::SingleQueue => "VKD3D_CONFIG single_queue",
        }
    }
}

/// How many Vulkan queues vkd3d-proton has in the family behind a D3D12
/// graphics queue, and where that count comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GraphicsQueues {
    pub(crate) count: u32,
    pub(crate) from: CountFrom,
}

/// The Vulkan queues vkd3d-proton has in the family it runs `queue` (one
/// of `device`'s): 1 under `single_queue` in `VKD3D_CONFIG`, read now
/// (vkd3d-proton read it when it made the first device), without asking the
/// driver; otherwise the driver's count. An error says why it is not known:
/// the device is not vkd3d-proton's (a native D3D12 driver), or a step of
/// the reading failed.
pub(crate) fn graphics_queues(
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
) -> Result<GraphicsQueues, String> {
    let config = std::env::var("VKD3D_CONFIG").unwrap_or_default();
    queues_in_use(&config, || family_queue_count(device, queue))
}

/// The count in use from `VKD3D_CONFIG`'s text and, only when `single_queue`
/// is absent, the driver's count: a proxy that does not forward the interop
/// interface (Streamline's) leaves the driver count unknown, which
/// `single_queue` does not need.
fn queues_in_use(
    vkd3d_config: &str,
    driver: impl FnOnce() -> Result<u32, String>,
) -> Result<GraphicsQueues, String> {
    if has_option(vkd3d_config, "single_queue") {
        return Ok(GraphicsQueues {
            count: 1,
            from: CountFrom::SingleQueue,
        });
    }
    Ok(GraphicsQueues {
        count: driver()?,
        from: CountFrom::Driver,
    })
}

/// Whether `option` is one of `config`'s options, as vkd3d-proton matches
/// them (`vkd3d_debug_list_has_member`): the whole text between `,` or `;`
/// separators, spaces included.
fn has_option(config: &str, option: &str) -> bool {
    config.split([',', ';']).any(|o| o == option)
}

/// The number of queues the driver offers in the Vulkan queue family that
/// vkd3d-proton runs `queue` (one of `device`'s) on: its `queueCount`.
/// An error says why it is not known: the device is not vkd3d-proton's
/// (a native D3D12 driver), or a step of the reading failed.
fn family_queue_count(device: &ID3D12Device, queue: &ID3D12CommandQueue) -> Result<u32, String> {
    let mut raw = std::ptr::null_mut();
    // SAFETY: a live device; `raw` receives a referenced interface on success.
    unsafe { device.query(&IID_DXVK_INTEROP_DEVICE, &mut raw) }
        .ok()
        .map_err(|e| {
            format!("the D3D12 device is not vkd3d-proton's (no ID3D12DXVKInteropDevice: {e})")
        })?;
    let interop = Interop(raw);
    let (mut instance, mut physical_device, mut vk_device) = (
        std::ptr::null_mut(),
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    );
    // SAFETY: a live interface and three out pointers that live through the call.
    unsafe {
        (interop.vtbl().get_vulkan_handles)(
            interop.0,
            &mut instance,
            &mut physical_device,
            &mut vk_device,
        )
    }
    .ok()
    .map_err(|e| format!("vkd3d-proton gave no Vulkan handles: {e}"))?;
    let mut vk_queue = std::ptr::null_mut();
    let mut family = u32::MAX;
    // SAFETY: a live interface, a live queue of its device, and out pointers
    // that live through the call.
    unsafe {
        (interop.vtbl().get_vulkan_queue_info)(
            interop.0,
            queue.as_raw(),
            &mut vk_queue,
            &mut family,
        )
    }
    .ok()
    .map_err(|e| format!("vkd3d-proton gave no Vulkan queue family for the queue: {e}"))?;
    let get_proc = instance_proc_addr()?;
    // SAFETY: the instance vkd3d-proton made through this module, and a
    // terminated name.
    let properties = unsafe {
        get_proc(
            instance,
            c"vkGetPhysicalDeviceQueueFamilyProperties".as_ptr().cast(),
        )
    };
    if properties.is_null() {
        return Err("Vulkan gave no vkGetPhysicalDeviceQueueFamilyProperties".to_owned());
    }
    // SAFETY: the function the Vulkan loader gave for that name.
    let properties =
        unsafe { std::mem::transmute::<*const c_void, GetQueueFamilyProperties>(properties) };
    let mut count = 0;
    // SAFETY: the instance's physical device; with no array the call only
    // writes the family count.
    unsafe { properties(physical_device, &mut count, std::ptr::null_mut()) };
    let mut families = vec![QueueFamilyProperties::default(); count as usize];
    // SAFETY: `families` holds `count` entries, and the call writes at most `count`.
    unsafe { properties(physical_device, &mut count, families.as_mut_ptr()) };
    families
        .get(family as usize)
        .map(|f| f.queue_count)
        .ok_or_else(|| format!("Vulkan has no queue family {family} ({count} families)"))
}

/// `vkGetInstanceProcAddr` of the Vulkan module vkd3d-proton loaded: it
/// tries `winevulkan.dll`, then `vulkan-1.dll` (`libs/d3d12core/main.c`),
/// and its handles are that module's.
fn instance_proc_addr() -> Result<GetInstanceProcAddr, String> {
    for name in ["winevulkan.dll", "vulkan-1.dll"] {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: a terminated name. No reference to the module is taken:
        // vkd3d-proton keeps it loaded while its device lives.
        let module = unsafe { GetModuleHandleW(wide.as_ptr()) };
        if module.is_null() {
            continue;
        }
        // SAFETY: a loaded module and a terminated name.
        let Some(proc) =
            (unsafe { GetProcAddress(module, c"vkGetInstanceProcAddr".as_ptr().cast()) })
        else {
            continue;
        };
        // SAFETY: `vkGetInstanceProcAddr` has this signature (Vulkan's
        // `PFN_vkGetInstanceProcAddr`).
        return Ok(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, GetInstanceProcAddr>(proc)
        });
    }
    Err("neither winevulkan.dll nor vulkan-1.dll is loaded with vkGetInstanceProcAddr".to_owned())
}

#[cfg(test)]
mod tests {
    use super::{CountFrom, GraphicsQueues, queues_in_use};

    const DRIVER_16: GraphicsQueues = GraphicsQueues {
        count: 16,
        from: CountFrom::Driver,
    };
    const SINGLE: GraphicsQueues = GraphicsQueues {
        count: 1,
        from: CountFrom::SingleQueue,
    };

    fn driver_16() -> Result<u32, String> {
        Ok(16)
    }

    fn driver_unavailable() -> Result<u32, String> {
        Err("no ID3D12DXVKInteropDevice".to_owned())
    }

    // vkd3d-proton's option list: names separated by `,` or `;`, each
    // matched whole (`vkd3d_debug_list_has_member`).
    #[test]
    fn single_queue_makes_the_count_one() {
        for config in [
            "single_queue",
            "fault,single_queue",
            "single_queue;breadcrumbs",
            "a,single_queue;b",
        ] {
            assert_eq!(
                queues_in_use(config, driver_16),
                Ok(SINGLE),
                "VKD3D_CONFIG={config:?}"
            );
        }
    }

    // Streamline's queue proxy may not forward the interop interface: the
    // driver's count is unknown, and `single_queue` still says 1.
    #[test]
    fn single_queue_needs_no_driver_count() {
        let asked = std::cell::Cell::new(false);
        let counted = queues_in_use("fault,single_queue", || {
            asked.set(true);
            driver_unavailable()
        });
        assert_eq!(counted, Ok(SINGLE));
        assert!(!asked.get(), "the driver was queried under single_queue");
    }

    #[test]
    fn other_options_keep_the_driver_count() {
        for config in [
            "",
            "fault",
            "single_queue_x",
            "no_single_queue",
            " single_queue",
            "single_queue ",
        ] {
            assert_eq!(
                queues_in_use(config, driver_16),
                Ok(DRIVER_16),
                "VKD3D_CONFIG={config:?}"
            );
        }
    }

    #[test]
    fn an_unknown_driver_count_stays_unknown_without_single_queue() {
        assert_eq!(
            queues_in_use("fault", driver_unavailable),
            Err("no ID3D12DXVKInteropDevice".to_owned())
        );
    }
}
