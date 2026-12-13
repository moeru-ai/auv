//! Windows COM (`IDispatch`) transport for VirtualBox 7.x (`VirtualBox.VirtualBox`).
//!
//! Runs on a dedicated warm worker thread so COM apartment ownership,
//! `ISession::LockMachine(Shared)` lifetime, and `UnlockMachine` teardown stay
//! thread-affine while exposing a `Send + Sync` handle to the driver session.

use std::sync::mpsc;
use std::thread;

use auv_driver_common::{DriverError, DriverResult};
use windows::Win32::System::Com::{
  CLSCTX_ALL, CLSIDFromProgID, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, DISPATCH_FLAGS, DISPATCH_METHOD,
  DISPATCH_PROPERTYGET, DISPPARAMS, EXCEPINFO, IDispatch, SAFEARRAY,
};
use windows::Win32::System::Ole::{
  SafeArrayAccessData, SafeArrayCreateVector, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData,
};
use windows::Win32::System::Variant::{VARENUM, VT_ARRAY, VT_BYREF, VT_DISPATCH, VT_I4, VT_UI1, VT_UI4, VT_VARIANT};
use windows::core::{BSTR, GUID, HSTRING, Interface as _, PCWSTR, VARIANT};

/// `BitmapFormat_RGBA` (`'R' | ('G'<<8) | ('B'<<16) | ('A'<<24)`) in VirtualBox `IDisplay`.
pub const BITMAP_FORMAT_RGBA: u32 = 0x4142_4752;
/// `LockType_Shared` in VirtualBox `IMachine::LockMachine`.
const LOCK_TYPE_SHARED: i32 = 1;
const LOCALE_USER_DEFAULT: u32 = 0x0400;

#[derive(Debug)]
enum ComRequest {
  GetResolution {
    reply: mpsc::Sender<DriverResult<(u32, u32)>>,
  },
  CaptureRgba {
    reply: mpsc::Sender<DriverResult<(u32, u32, Vec<u8>)>>,
  },
  PutMouseEventAbsolute {
    x: i32,
    y: i32,
    dz: i32,
    dw: i32,
    button_mask: i32,
    reply: mpsc::Sender<DriverResult<()>>,
  },
  PutScancodes {
    scancodes: Vec<u8>,
    reply: mpsc::Sender<DriverResult<()>>,
  },
  Shutdown,
}

/// Persistent warm VirtualBox COM worker owned by [`crate::backend::VboxBackend`].
pub struct ComWorker {
  sender: mpsc::Sender<ComRequest>,
  handle: Option<thread::JoinHandle<()>>,
}

impl ComWorker {
  pub fn spawn(vm: String) -> DriverResult<Self> {
    let (sender, receiver) = mpsc::channel();
    let handle = thread::Builder::new()
      .name(format!("auv-vbox-com-{vm}"))
      .spawn(move || run_worker(vm, receiver))
      .map_err(|error| backend(format!("failed to spawn VirtualBox COM worker thread: {error}")))?;
    Ok(Self {
      sender,
      handle: Some(handle),
    })
  }

  pub fn get_resolution(&self) -> DriverResult<(u32, u32)> {
    let (reply, rx) = mpsc::channel();
    self.sender.send(ComRequest::GetResolution { reply }).map_err(|_| backend("VirtualBox COM worker exited"))?;
    rx.recv().map_err(|_| backend("VirtualBox COM worker dropped reply"))?
  }

  pub fn capture_rgba(&self) -> DriverResult<(u32, u32, Vec<u8>)> {
    let (reply, rx) = mpsc::channel();
    self.sender.send(ComRequest::CaptureRgba { reply }).map_err(|_| backend("VirtualBox COM worker exited"))?;
    rx.recv().map_err(|_| backend("VirtualBox COM worker dropped reply"))?
  }

  pub fn put_mouse_event_absolute(&self, x: i32, y: i32, dz: i32, dw: i32, button_mask: i32) -> DriverResult<()> {
    let (reply, rx) = mpsc::channel();
    self
      .sender
      .send(ComRequest::PutMouseEventAbsolute {
        x,
        y,
        dz,
        dw,
        button_mask,
        reply,
      })
      .map_err(|_| backend("VirtualBox COM worker exited"))?;
    rx.recv().map_err(|_| backend("VirtualBox COM worker dropped reply"))?
  }

  pub fn put_scancodes(&self, scancodes: Vec<u8>) -> DriverResult<()> {
    let (reply, rx) = mpsc::channel();
    self.sender.send(ComRequest::PutScancodes { scancodes, reply }).map_err(|_| backend("VirtualBox COM worker exited"))?;
    rx.recv().map_err(|_| backend("VirtualBox COM worker dropped reply"))?
  }
}

impl Drop for ComWorker {
  fn drop(&mut self) {
    let _ = self.sender.send(ComRequest::Shutdown);
    if let Some(handle) = self.handle.take() {
      let _ = handle.join();
    }
  }
}

struct ComConnection {
  session: IDispatch,
  display: IDispatch,
  mouse: IDispatch,
  keyboard: IDispatch,
}

impl Drop for ComConnection {
  fn drop(&mut self) {
    // Release the shared VM lock cleanly when reconnecting or shutting down.
    let _ = invoke_dispatch(&self.session, "UnlockMachine", DISPATCH_METHOD, &mut []);
  }
}

fn run_worker(vm: String, receiver: mpsc::Receiver<ComRequest>) {
  // SAFETY: One thread initializes COM for its lifetime and calls CoUninitialize before exiting.
  let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
  let should_uninit = com_init.is_ok();
  let mut connection: Option<ComConnection> = None;

  while let Ok(request) = receiver.recv() {
    match request {
      ComRequest::Shutdown => break,
      ComRequest::GetResolution { reply } => {
        let result = with_reconnect(&vm, &mut connection, get_screen_resolution);
        let _ = reply.send(result);
      }
      ComRequest::CaptureRgba { reply } => {
        let result = with_reconnect(&vm, &mut connection, take_screenshot_rgba);
        let _ = reply.send(result);
      }
      ComRequest::PutMouseEventAbsolute {
        x,
        y,
        dz,
        dw,
        button_mask,
        reply,
      } => {
        let result = with_reconnect(&vm, &mut connection, |conn| put_mouse_event_absolute(&conn.mouse, x, y, dz, dw, button_mask));
        let _ = reply.send(result);
      }
      ComRequest::PutScancodes { scancodes, reply } => {
        let result = with_reconnect(&vm, &mut connection, |conn| put_scancodes(&conn.keyboard, &scancodes));
        let _ = reply.send(result);
      }
    }
  }

  drop(connection);
  if should_uninit {
    // SAFETY: Matches the successful CoInitializeEx on this thread after all COM interfaces are dropped.
    unsafe { CoUninitialize() };
  }
}

fn with_reconnect<T>(
  vm: &str,
  connection: &mut Option<ComConnection>,
  mut op: impl FnMut(&ComConnection) -> DriverResult<T>,
) -> DriverResult<T> {
  if connection.is_none() {
    *connection = Some(connect_vm(vm)?);
  }
  match op(connection.as_ref().expect("connection initialized")) {
    Ok(value) => Ok(value),
    Err(first_error) => {
      // Drop stale COM handles (for example after a VM reset) and retry once.
      *connection = None;
      let fresh = connect_vm(vm).map_err(|_| first_error)?;
      let result = op(&fresh);
      if result.is_ok() {
        *connection = Some(fresh);
      }
      result
    }
  }
}

fn connect_vm(vm: &str) -> DriverResult<ComConnection> {
  let vbox = create_dispatch("VirtualBox.VirtualBox")?;
  let session = create_dispatch("VirtualBox.Session")?;

  let mut find_args = [VARIANT::from(BSTR::from(vm))];
  let machine_var = invoke_dispatch(&vbox, "FindMachine", DISPATCH_METHOD, &mut find_args)?;
  let machine = variant_to_dispatch(&machine_var, "FindMachine")?;

  let mut lock_args = [dispatch_variant(&session), VARIANT::from(LOCK_TYPE_SHARED)];
  invoke_dispatch(&machine, "LockMachine", DISPATCH_METHOD, &mut lock_args)?;

  // Ensure UnlockMachine runs if fetching Console/Display/Mouse/Keyboard fails.
  let console_result = (|| -> DriverResult<ComConnection> {
    let console_var = invoke_dispatch(&session, "Console", DISPATCH_PROPERTYGET, &mut [])?;
    let console = variant_to_dispatch(&console_var, "Session.Console")?;

    let display_var = invoke_dispatch(&console, "Display", DISPATCH_PROPERTYGET, &mut [])?;
    let display = variant_to_dispatch(&display_var, "Console.Display")?;

    let mouse_var = invoke_dispatch(&console, "Mouse", DISPATCH_PROPERTYGET, &mut [])?;
    let mouse = variant_to_dispatch(&mouse_var, "Console.Mouse")?;

    let keyboard_var = invoke_dispatch(&console, "Keyboard", DISPATCH_PROPERTYGET, &mut [])?;
    let keyboard = variant_to_dispatch(&keyboard_var, "Console.Keyboard")?;

    Ok(ComConnection {
      session: session.clone(),
      display,
      mouse,
      keyboard,
    })
  })();

  if console_result.is_err() {
    let _ = invoke_dispatch(&session, "UnlockMachine", DISPATCH_METHOD, &mut []);
  }
  console_result
}

fn get_screen_resolution(conn: &ComConnection) -> DriverResult<(u32, u32)> {
  // NOTICE: VirtualBox's typelib marshaler (`IDisplay::GetScreenResolution`)
  // requires exact typed BYREF out pointers (`VT_UI4|VT_BYREF` for `ULONG*`
  // and `VT_I4|VT_BYREF` for `LONG*` / enum) rather than `VT_VARIANT|VT_BYREF`
  // (which fails with `DISP_E_TYPEMISMATCH` / `0x80020005` on arg_err=5).
  let mut width: u32 = 0;
  let mut height: u32 = 0;
  let mut bpp: u32 = 0;
  let mut x_origin: i32 = 0;
  let mut y_origin: i32 = 0;
  let mut monitor_status: i32 = 0;

  let mut args = [
    VARIANT::from(0u32),
    byref_u32(&mut width),
    byref_u32(&mut height),
    byref_u32(&mut bpp),
    byref_i32(&mut x_origin),
    byref_i32(&mut y_origin),
    byref_i32(&mut monitor_status),
  ];
  invoke_dispatch(&conn.display, "GetScreenResolution", DISPATCH_METHOD, &mut args)?;
  drop(args);

  if width == 0 || height == 0 {
    return Err(backend("VirtualBox VM screen resolution is 0x0 (guest display not ready)"));
  }
  Ok((width, height))
}

fn take_screenshot_rgba(conn: &ComConnection) -> DriverResult<(u32, u32, Vec<u8>)> {
  let (width, height) = get_screen_resolution(conn)?;
  let mut args = [
    VARIANT::from(0u32),
    VARIANT::from(width),
    VARIANT::from(height),
    VARIANT::from(BITMAP_FORMAT_RGBA),
  ];
  let result = invoke_dispatch(&conn.display, "TakeScreenShotToArray", DISPATCH_METHOD, &mut args)?;
  let bytes = variant_to_bytes(&result)?;
  let expected = (width as usize).saturating_mul(height as usize).saturating_mul(4);
  if bytes.len() != expected {
    return Err(backend(format!(
      "VirtualBox TakeScreenShotToArray returned {} bytes for {}x{} RGBA (expected {expected})",
      bytes.len(),
      width,
      height
    )));
  }
  Ok((width, height, bytes))
}

fn put_mouse_event_absolute(mouse: &IDispatch, x: i32, y: i32, dz: i32, dw: i32, button_mask: i32) -> DriverResult<()> {
  let mut args = [
    VARIANT::from(x),
    VARIANT::from(y),
    VARIANT::from(dz),
    VARIANT::from(dw),
    VARIANT::from(button_mask),
  ];
  invoke_dispatch(mouse, "PutMouseEventAbsolute", DISPATCH_METHOD, &mut args)?;
  Ok(())
}

fn put_scancodes(keyboard: &IDispatch, scancodes: &[u8]) -> DriverResult<()> {
  if scancodes.is_empty() {
    return Ok(());
  }
  let array_var = scancodes_to_variant(scancodes)?;
  let mut args = [array_var];
  invoke_dispatch(keyboard, "PutScancodes", DISPATCH_METHOD, &mut args)?;
  Ok(())
}

fn create_dispatch(prog_id: &str) -> DriverResult<IDispatch> {
  let wide = HSTRING::from(prog_id);
  // SAFETY: `wide` is a valid null-terminated UTF-16 string.
  let clsid = unsafe { CLSIDFromProgID(&wide) }.map_err(|error| backend(format!("CLSIDFromProgID({prog_id}) failed: {error}")))?;
  // SAFETY: COM is initialized on this worker thread; CLSCTX_ALL activates VBoxSVC/VBoxC.
  unsafe { CoCreateInstance(&clsid, None, CLSCTX_ALL) }.map_err(|error| backend(format!("CoCreateInstance({prog_id}) failed: {error}")))
}

/// Calls a COM `IDispatch` method or property getter, reversing `args_forward`
/// into the right-to-left order required by `DISPPARAMS.rgvarg`.
fn invoke_dispatch(disp: &IDispatch, name: &str, flags: DISPATCH_FLAGS, args_forward: &mut [VARIANT]) -> DriverResult<VARIANT> {
  let wide = HSTRING::from(name);
  let names = [PCWSTR(wide.as_ptr())];
  let mut dispid = 0i32;
  // SAFETY: `names` holds one valid null-terminated UTF-16 string pointer.
  unsafe { disp.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, LOCALE_USER_DEFAULT, &mut dispid) }
    .map_err(|error| backend(format!("IDispatch::GetIDsOfNames({name}) failed: {error}")))?;

  // NOTICE: IDispatch::Invoke expects arguments in reverse order (last IDL parameter at index 0).
  args_forward.reverse();
  let dispparams = DISPPARAMS {
    rgvarg: if args_forward.is_empty() {
      std::ptr::null_mut()
    } else {
      args_forward.as_mut_ptr()
    },
    rgdispidNamedArgs: std::ptr::null_mut(),
    cArgs: args_forward.len() as u32,
    cNamedArgs: 0,
  };
  let mut result = VARIANT::default();
  let mut excep_info = EXCEPINFO::default();
  let mut arg_err = 0u32;

  // SAFETY: `dispparams` points into `args_forward` for the duration of this synchronous call.
  let invoke_res = unsafe {
    disp.Invoke(
      dispid,
      &GUID::zeroed(),
      LOCALE_USER_DEFAULT,
      flags,
      &dispparams,
      Some(&mut result),
      Some(&mut excep_info),
      Some(&mut arg_err),
    )
  };
  args_forward.reverse();

  if let Err(error) = invoke_res {
    let description = excep_info.bstrDescription.to_string();
    let source = excep_info.bstrSource.to_string();
    let detail = if !description.is_empty() {
      format!("{error} ({source}: {description})")
    } else {
      format!("{error} (arg_err={arg_err})")
    };
    return Err(backend(format!("VirtualBox COM {name} failed: {detail}")));
  }
  Ok(result)
}

fn dispatch_variant(disp: &IDispatch) -> VARIANT {
  // SAFETY: Transfers one owned COM reference from `disp.clone().into_raw()` into a
  // zeroed raw VARIANT; `VARIANT::drop` calls `VariantClear` to release it.
  unsafe {
    let mut raw: windows::core::imp::VARIANT = std::mem::zeroed();
    raw.Anonymous.Anonymous.vt = VT_DISPATCH.0;
    raw.Anonymous.Anonymous.Anonymous.pdispVal = disp.clone().into_raw();
    VARIANT::from_raw(raw)
  }
}

fn byref_u32(target: &mut u32) -> VARIANT {
  // SAFETY: Caller guarantees `target` outlives the returned BYREF VARIANT.
  // `VariantClear` does not free the referent of a `VT_BYREF` VARIANT.
  unsafe {
    let mut raw: windows::core::imp::VARIANT = std::mem::zeroed();
    raw.Anonymous.Anonymous.vt = VT_UI4.0 | VT_BYREF.0;
    raw.Anonymous.Anonymous.Anonymous.pulVal = target as *mut u32;
    VARIANT::from_raw(raw)
  }
}

fn byref_i32(target: &mut i32) -> VARIANT {
  // SAFETY: Caller guarantees `target` outlives the returned BYREF VARIANT.
  // `VariantClear` does not free the referent of a `VT_BYREF` VARIANT.
  unsafe {
    let mut raw: windows::core::imp::VARIANT = std::mem::zeroed();
    raw.Anonymous.Anonymous.vt = VT_I4.0 | VT_BYREF.0;
    raw.Anonymous.Anonymous.Anonymous.plVal = target as *mut i32;
    VARIANT::from_raw(raw)
  }
}

fn scancodes_to_variant(scancodes: &[u8]) -> DriverResult<VARIANT> {
  // SAFETY: Creates a 1-D SAFEARRAY of VT_I4 with `scancodes.len()` elements.
  let psa = unsafe { SafeArrayCreateVector(VT_I4, 0, scancodes.len() as u32) };
  if psa.is_null() {
    return Err(backend("SafeArrayCreateVector failed for VirtualBox PutScancodes"));
  }
  let mut data_ptr = std::ptr::null_mut();
  // SAFETY: `psa` is a valid non-null SAFEARRAY of i32 elements.
  unsafe { SafeArrayAccessData(psa, &mut data_ptr) }
    .map_err(|error| backend(format!("SafeArrayAccessData failed for PutScancodes: {error}")))?;
  // SAFETY: `data_ptr` points to `scancodes.len()` contiguous `i32` slots.
  unsafe {
    let slice = std::slice::from_raw_parts_mut(data_ptr as *mut i32, scancodes.len());
    for (slot, &byte) in slice.iter_mut().zip(scancodes) {
      *slot = i32::from(byte);
    }
    let _ = SafeArrayUnaccessData(psa);
  }
  // SAFETY: Transfers ownership of `psa` into the VARIANT; `VARIANT::drop` calls `VariantClear` -> `SafeArrayDestroy`.
  Ok(unsafe {
    let mut raw: windows::core::imp::VARIANT = std::mem::zeroed();
    raw.Anonymous.Anonymous.vt = VT_ARRAY.0 | VT_I4.0;
    raw.Anonymous.Anonymous.Anonymous.parray = psa.cast();
    VARIANT::from_raw(raw)
  })
}

fn variant_to_dispatch(var: &VARIANT, context: &str) -> DriverResult<IDispatch> {
  // SAFETY: Reads the vt tag and clones the borrowed `IDispatch` pointer without stealing ownership.
  unsafe {
    let inner = &var.as_raw().Anonymous.Anonymous;
    if inner.vt == VT_DISPATCH.0 {
      if let Some(disp) = IDispatch::from_raw_borrowed(&inner.Anonymous.pdispVal) {
        return Ok(disp.clone());
      }
      return Err(backend(format!("VirtualBox COM {context} returned null IDispatch (is the VM running?)")));
    }
    Err(backend(format!("VirtualBox COM {context} returned unexpected VARIANT type {}", inner.vt)))
  }
}

fn variant_to_u32(var: &VARIANT, field: &str) -> DriverResult<u32> {
  if var.is_empty() {
    return Err(backend(format!("VirtualBox {field} output parameter was empty")));
  }
  u32::try_from(var).map_err(|error| backend(format!("failed to read VirtualBox {field} as u32: {error}")))
}

fn variant_to_bytes(var: &VARIANT) -> DriverResult<Vec<u8>> {
  // SAFETY: Checks `vt` before dereferencing `parray` and unaccesses the SAFEARRAY before returning.
  unsafe {
    let inner = &var.as_raw().Anonymous.Anonymous;
    let vt = inner.vt;
    if (vt & VT_ARRAY.0) == 0 {
      return Err(backend(format!("TakeScreenShotToArray did not return a SAFEARRAY (vt={vt})")));
    }
    let elem_vt = VARENUM(vt & !VT_ARRAY.0);
    let psa: *const SAFEARRAY = inner.Anonymous.parray.cast();
    if psa.is_null() {
      return Err(backend("TakeScreenShotToArray returned a null SAFEARRAY"));
    }
    let lbound = SafeArrayGetLBound(psa, 1).map_err(|error| backend(format!("SafeArrayGetLBound failed: {error}")))?;
    let ubound = SafeArrayGetUBound(psa, 1).map_err(|error| backend(format!("SafeArrayGetUBound failed: {error}")))?;
    if ubound < lbound {
      return Ok(Vec::new());
    }
    let len = usize::try_from(ubound - lbound + 1).map_err(|_| backend("SAFEARRAY length overflow"))?;
    let mut data_ptr = std::ptr::null_mut();
    SafeArrayAccessData(psa, &mut data_ptr).map_err(|error| backend(format!("SafeArrayAccessData failed: {error}")))?;

    let result = if elem_vt == VT_UI1 {
      let slice = std::slice::from_raw_parts(data_ptr as *const u8, len);
      Ok(slice.to_vec())
    } else if elem_vt == VT_VARIANT {
      let slice = std::slice::from_raw_parts(data_ptr as *const VARIANT, len);
      let mut out = Vec::with_capacity(len);
      for item in slice {
        let value = variant_to_u32(item, "pixel byte")?;
        out.push(value as u8);
      }
      Ok(out)
    } else {
      Err(backend(format!("unexpected TakeScreenShotToArray SAFEARRAY element type {elem_vt:?}")))
    };

    let _ = SafeArrayUnaccessData(psa);
    result
  }
}

fn backend(message: impl Into<String>) -> DriverError {
  DriverError::Backend {
    message: message.into(),
  }
}
