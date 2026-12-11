use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::sync::{mpsc, OnceLock};
use std::thread;
use std::time::Instant;

use capture::{Point, Rect};
use windows::core::Interface;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Variant::{
    VariantClear, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_DISPATCH, VT_I4,
};
use windows::Win32::UI::Accessibility::{
    AccessibleChildren, AccessibleObjectFromWindow, CUIAutomation, IAccessible, IUIAutomation,
    IUIAutomationCacheRequest, IUIAutomationElement, TreeScope, TreeScope_Children,
    TreeScope_Element, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
    UIA_IsOffscreenPropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    IsHungAppWindow, SendMessageTimeoutW, OBJID_CLIENT, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_NULL,
};

#[derive(Debug, Clone)]
pub struct UiaQueryResult {
    pub seq: u64,
    pub hwnd_raw: isize,
    pub point: Point,
    pub rects: Vec<Rect>,
}

enum UiaTask {
    WindowPointDescent {
        seq: u64,
        hwnd_raw: isize,
        window_rect: Rect,
        point: Point,
        deadline_ms: u64,
        reply: mpsc::Sender<UiaQueryResult>,
    },
}

/// Shared lazy STA UIA worker so repeated snapshots reuse one COM apartment thread.
pub fn shared_uia_worker() -> &'static UiaWorker {
    static WORKER: OnceLock<UiaWorker> = OnceLock::new();
    WORKER.get_or_init(UiaWorker::spawn)
}

/// Dedicated STA COM thread running `CUIAutomation` with a reusable cache request
/// so hover element detection never blocks the UI thread or stalls on per-node COM RPCs.
#[derive(Debug)]
pub struct UiaWorker {
    tx: mpsc::Sender<UiaTask>,
}

impl UiaWorker {
    pub fn spawn() -> Self {
        let (tx, rx) = mpsc::channel::<UiaTask>();
        thread::Builder::new()
            .name("flashpin-uia-sta".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let automation: Option<IUIAutomation> =
                    CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok();
                let cache_req: Option<IUIAutomationCacheRequest> =
                    automation.as_ref().and_then(|a| build_cache_request(a));

                while let Ok(task) = rx.recv() {
                    // Drain stale intermediate hover requests and process only the newest point,
                    // while always replying on the caller's persistent channel.
                    let mut latest = task;
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                    }
                    match latest {
                        UiaTask::WindowPointDescent {
                            seq,
                            hwnd_raw,
                            window_rect,
                            point,
                            deadline_ms,
                            reply,
                        } => {
                            let rects = match (&automation, &cache_req) {
                                (Some(uia), Some(req)) => query_uia_at_point_in_hwnd(
                                    uia,
                                    req,
                                    HWND(hwnd_raw as *mut c_void),
                                    window_rect,
                                    point,
                                    deadline_ms,
                                ),
                                _ => Vec::new(),
                            };
                            let _ = reply.send(UiaQueryResult {
                                seq,
                                hwnd_raw,
                                point,
                                rects,
                            });
                        }
                    }
                }
                CoUninitialize();
            })
            .ok();
        Self { tx }
    }

    /// Submits a non-blocking cached spatial UIA descent query inside `hwnd_raw` anchored at `point`.
    /// Delivers `UiaQueryResult` onto the caller-owned persistent channel without blocking the UI thread.
    pub fn submit_point_in_window(
        &self,
        seq: u64,
        hwnd_raw: isize,
        window_rect: Rect,
        point: Point,
        budget_ms: u64,
        reply: mpsc::Sender<UiaQueryResult>,
    ) -> bool {
        if hwnd_raw == 0 || budget_ms == 0 {
            return false;
        }
        self.tx
            .send(UiaTask::WindowPointDescent {
                seq,
                hwnd_raw,
                window_rect,
                point,
                deadline_ms: budget_ms,
                reply,
            })
            .is_ok()
    }
}

unsafe fn build_cache_request(uia: &IUIAutomation) -> Option<IUIAutomationCacheRequest> {
    let req = uia.CreateCacheRequest().ok()?;
    let _ = req.AddProperty(UIA_BoundingRectanglePropertyId);
    let _ = req.AddProperty(UIA_IsOffscreenPropertyId);
    let _ = req.AddProperty(UIA_ControlTypePropertyId);
    let _ = req.SetTreeScope(TreeScope(TreeScope_Element.0 | TreeScope_Children.0));
    if let Ok(cond) = uia.ControlViewCondition() {
        let _ = req.SetTreeFilter(&cond);
    }
    Some(req)
}

/// Checks whether a window responds promptly to `WM_NULL` so COM/UIA/MSAA never stalls on hung apps.
pub(crate) unsafe fn is_hwnd_responsive(hwnd: HWND, timeout_ms: u32) -> bool {
    if hwnd.0.is_null() || IsHungAppWindow(hwnd).as_bool() {
        return false;
    }
    let mut lresult: usize = 0;
    SendMessageTimeoutW(
        hwnd,
        WM_NULL,
        WPARAM(0),
        LPARAM(0),
        SMTO_ABORTIFHUNG | SMTO_BLOCK,
        timeout_ms,
        Some(&mut lresult),
    )
    .0 != 0
}

#[inline]
fn rect_contains(r: Rect, pt: Point) -> bool {
    pt.x >= r.x && pt.x < r.right() && pt.y >= r.y && pt.y < r.bottom()
}

/// Spatially descends from `hwnd`'s UIA root into cached child controls whose bounds contain `pt`.
/// Preserves full-window wrapper containers (`RootView`, `BrowserView`, `ShellTabWindowClass`, `CoreWindow`)
/// across intermediate hops so inner Explorer/Chrome/UWP elements are reached quickly via batch caching.
unsafe fn query_uia_at_point_in_hwnd(
    uia: &IUIAutomation,
    cache_req: &IUIAutomationCacheRequest,
    hwnd: HWND,
    window_rect: Rect,
    pt: Point,
    budget_ms: u64,
) -> Vec<Rect> {
    const MAX_DEPTH: usize = 24;
    const MAX_WRAPPER_HOPS: usize = 12;
    const MAX_CACHE_CALLS: usize = 40;
    const MAX_BRANCHES_PER_LEVEL: usize = 3;
    const MIN_ELEMENT_SIZE: i32 = 32;

    if !is_hwnd_responsive(hwnd, 30) {
        return Vec::new();
    }

    let t0 = Instant::now();
    let Ok(root) = uia.ElementFromHandleBuildCache(hwnd, cache_req) else {
        return Vec::new();
    };

    let mut found_rects: Vec<Rect> = Vec::new();
    let mut cache_calls: usize = 1;
    let mut stack: Vec<(IUIAutomationElement, Rect, usize, usize)> =
        vec![(root, window_rect, 0, 0)];

    while let Some((elem, parent_rect, depth, same_rect_hops)) = stack.pop() {
        if t0.elapsed().as_millis() as u64 >= budget_ms || depth >= MAX_DEPTH {
            continue;
        }
        let Ok(children) = elem.GetCachedChildren() else {
            continue;
        };
        let len = children.Length().unwrap_or(0).clamp(0, 200);
        if len == 0 {
            continue;
        }

        let mut matches: Vec<(IUIAutomationElement, Rect, bool, i64, usize)> = Vec::new();
        for i in 0..len {
            if t0.elapsed().as_millis() as u64 >= budget_ms {
                break;
            }
            let Ok(child) = children.GetElement(i) else {
                continue;
            };
            let offscreen = child
                .CachedIsOffscreen()
                .map(|b| b.as_bool())
                .unwrap_or(false);
            if offscreen {
                continue;
            }
            let ctrl_type = child.CachedControlType().map(|c| c.0).unwrap_or(0);
            // Skip leaf text/scrollbar/thumb/separator chrome so modal/panel containers aren't crowded out.
            if matches!(ctrl_type, 50014 | 50020 | 50027 | 50038) {
                continue;
            }
            let Ok(rc) = child.CachedBoundingRectangle() else {
                continue;
            };
            let raw = Rect::new(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top);
            let Some(inter) = raw.intersect(window_rect) else {
                continue;
            };
            if inter.width < MIN_ELEMENT_SIZE
                || inter.height < MIN_ELEMENT_SIZE
                || !rect_contains(inter, pt)
            {
                continue;
            }

            let next_hops = if inter == parent_rect {
                same_rect_hops + 1
            } else {
                0
            };
            if next_hops > MAX_WRAPPER_HOPS {
                continue;
            }

            if inter != window_rect && !found_rects.contains(&inter) {
                found_rects.push(inter);
            }
            // Prefer semantic container roles (Custom, Group, Document, Window, Pane) when picking branches.
            let is_container = matches!(ctrl_type, 50025 | 50026 | 50030 | 50032 | 50033);
            let area = (inter.width as i64) * (inter.height as i64);
            matches.push((child, inter, is_container, area, next_hops));
        }

        if matches.is_empty() {
            continue;
        }
        matches.sort_by_key(|(_, _, is_container, area, _)| (!*is_container, *area));

        // Push in reverse priority onto LIFO stack so the highest-priority container is explored first,
        // while keeping up to MAX_BRANCHES_PER_LEVEL alternatives.
        let take_n = matches.len().min(MAX_BRANCHES_PER_LEVEL);
        for (child, inter, _, _, next_hops) in matches.into_iter().take(take_n).rev() {
            if cache_calls >= MAX_CACHE_CALLS || t0.elapsed().as_millis() as u64 >= budget_ms {
                break;
            }
            cache_calls += 1;
            if let Ok(updated) = child.BuildUpdatedCache(cache_req) {
                stack.push((updated, inter, depth + 1, next_hops));
            }
        }
    }

    found_rects.retain(|&r| r != window_rect && rect_contains(r, pt));
    found_rects.sort_by_key(|r| (r.width as i64) * (r.height as i64));
    found_rects
}

/// Captures visible child menu-item rects via MSAA (`IAccessible`) for an already
/// Z-order-validated, non-occluded, responsive transient popup HWND.
pub fn collect_popup_msaa_rects(hwnd: HWND, clip_rect: Rect, budget_ms: u128) -> Vec<Rect> {
    if hwnd.0.is_null() || !clip_rect.is_valid() {
        return Vec::new();
    }
    let start = Instant::now();
    let mut rects = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let mut acc_ptr: *mut c_void = std::ptr::null_mut();
        if AccessibleObjectFromWindow(hwnd, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut acc_ptr)
            .is_ok()
            && !acc_ptr.is_null()
        {
            let acc: IAccessible = std::mem::transmute(acc_ptr);
            collect_msaa_rects(&acc, clip_rect, &mut rects, 0, &start, budget_ms);
        }
    }
    rects.sort_by_key(|r| (r.width as i64) * (r.height as i64));
    rects
}

fn variant_i4(val: i32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_I4,
                Anonymous: VARIANT_0_0_0 { lVal: val },
                ..Default::default()
            }),
        },
    }
}

unsafe fn collect_msaa_rects(
    acc: &IAccessible,
    clip_rect: Rect,
    out: &mut Vec<Rect>,
    depth: usize,
    start: &Instant,
    budget_ms: u128,
) {
    if out.len() >= 128 || depth > 2 || start.elapsed().as_millis() >= budget_ms {
        return;
    }

    let mut self_var = variant_i4(0);
    let (mut x, mut y, mut w, mut h) = (0i32, 0i32, 0i32, 0i32);
    if acc
        .accLocation(&mut x, &mut y, &mut w, &mut h, &self_var)
        .is_ok()
    {
        if let Some(inter) = Rect::new(x, y, w, h).intersect(clip_rect) {
            if inter.width >= 8 && inter.height >= 8 && !out.contains(&inter) {
                out.push(inter);
            }
        }
    }
    let _ = VariantClear(&mut self_var);

    let count = acc.accChildCount().unwrap_or(0).clamp(0, 48) as usize;
    if count == 0 {
        return;
    }
    let mut children = vec![VARIANT::default(); count];
    let mut obtained = 0i32;
    if AccessibleChildren(acc, 0, &mut children, &mut obtained).is_ok() {
        for var in children.iter_mut().take(obtained.max(0) as usize) {
            if start.elapsed().as_millis() >= budget_ms || out.len() >= 128 {
                let _ = VariantClear(var);
                continue;
            }
            let vt = var.Anonymous.Anonymous.vt;
            if vt == VT_I4 {
                let (mut cx, mut cy, mut cw, mut ch) = (0i32, 0i32, 0i32, 0i32);
                if acc
                    .accLocation(&mut cx, &mut cy, &mut cw, &mut ch, var)
                    .is_ok()
                {
                    if let Some(inter) = Rect::new(cx, cy, cw, ch).intersect(clip_rect) {
                        if inter.width >= 8 && inter.height >= 8 && !out.contains(&inter) {
                            out.push(inter);
                        }
                    }
                }
            } else if vt == VT_DISPATCH {
                let disp_ptr = &*var.Anonymous.Anonymous.Anonymous.pdispVal;
                if let Some(disp) = disp_ptr.as_ref() {
                    if let Ok(sub_acc) = disp.cast::<IAccessible>() {
                        collect_msaa_rects(&sub_acc, clip_rect, out, depth + 1, start, budget_ms);
                    }
                }
            }
            let _ = VariantClear(var);
        }
    }
}
