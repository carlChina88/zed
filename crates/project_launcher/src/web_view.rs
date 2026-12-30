use anyhow::{Context as _, Result, anyhow};
use block2::{DynBlock, RcBlock};
use futures::channel::{mpsc, oneshot};
use gpui::{App, NativeView, Window};
use i18n::t;
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send,
    rc::Retained,
    runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSBitmapImageFileType, NSBitmapImageRep, NSImage,
    NSModalResponse, NSModalResponseOK, NSOpenPanel, NSTextField,
};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSNumber, NSPoint, NSRect, NSSize, NSString, NSURL,
    NSURLRequest, NSURLResponse,
};
use objc2_web_kit::{
    WKContentWorld, WKDownload, WKDownloadDelegate, WKFrameInfo, WKNavigation, WKNavigationAction,
    WKNavigationActionPolicy, WKNavigationDelegate, WKNavigationResponse,
    WKNavigationResponsePolicy, WKOpenPanelParameters, WKScriptMessage, WKScriptMessageHandler,
    WKSnapshotConfiguration, WKUIDelegate, WKUserContentController, WKUserScript,
    WKUserScriptInjectionTime, WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    path::{Path, PathBuf},
    ptr::NonNull,
};
use url::Url;

const MESSAGE_HANDLER: &str = "projectLauncher";

pub enum WebViewEvent {
    Message(String),
    Loaded,
    LoadFailed(String),
    ProcessTerminated,
    /// The page asked for a window at an address outside this machine.
    OpenUrl(String),
    Downloaded(String),
    DownloadFailed(String),
}

/// The pages whose messages a web view accepts.
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    scheme: String,
    host: String,
    port: isize,
}

impl Origin {
    pub fn of(url: &Url) -> Self {
        Self {
            scheme: url.scheme().to_string(),
            host: url.host_str().unwrap_or_default().to_string(),
            // WebKit reports a scheme's default port as 0.
            port: url.port().unwrap_or(0) as isize,
        }
    }

    pub fn files() -> Self {
        Self {
            scheme: "file".to_string(),
            host: String::new(),
            port: 0,
        }
    }
}

struct DelegateState {
    events: mpsc::UnboundedSender<WebViewEvent>,
    allowed_origin: Origin,
    downloads: RefCell<Vec<(Retained<WKDownload>, String)>>,
}

impl DelegateState {
    fn send(&self, event: WebViewEvent) {
        // The receiver is gone once the preview is closed, when late callbacks
        // no longer matter.
        self.events.unbounded_send(event).ok();
    }

    fn finish_download(&self, download: &WKDownload) -> Option<String> {
        let mut downloads = self.downloads.borrow_mut();
        let index = downloads
            .iter()
            .position(|(candidate, _)| std::ptr::eq(&**candidate, download))?;
        Some(downloads.swap_remove(index).1)
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class does not
    // implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateState]
    struct WebViewDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for WebViewDelegate {}

    // SAFETY: The method matches the protocol's signature.
    unsafe impl WKScriptMessageHandler for WebViewDelegate {
        #[unsafe(method(userContentController:didReceiveScriptMessage:))]
        fn did_receive_message(&self, _: &WKUserContentController, message: &WKScriptMessage) {
            // SAFETY: WebKit passes live objects on the main thread.
            let (is_main_frame, origin, body) = unsafe {
                let frame = message.frameInfo();
                let origin = frame.securityOrigin();
                (
                    frame.isMainFrame(),
                    Origin {
                        scheme: origin.protocol().to_string(),
                        host: origin.host().to_string(),
                        port: origin.port(),
                    },
                    message.body(),
                )
            };
            let state = self.ivars();
            if !is_main_frame || origin != state.allowed_origin {
                return;
            }
            if let Some(body) = body.downcast_ref::<NSString>() {
                state.send(WebViewEvent::Message(body.to_string()));
            }
        }
    }

    // SAFETY: The methods match the protocol's signatures.
    unsafe impl WKNavigationDelegate for WebViewDelegate {
        #[unsafe(method(webView:didFinishNavigation:))]
        fn did_finish_navigation(&self, _: &WKWebView, _: Option<&WKNavigation>) {
            self.ivars().send(WebViewEvent::Loaded);
        }

        #[unsafe(method(webView:didFailProvisionalNavigation:withError:))]
        fn did_fail_provisional_navigation(
            &self,
            _: &WKWebView,
            _: Option<&WKNavigation>,
            error: &NSError,
        ) {
            const CANCELLED: isize = -999;
            // WebKit's own domain reports a navigation that became a download.
            const INTERRUPTED: isize = 102;
            if !matches!(error.code(), CANCELLED | INTERRUPTED) {
                self.ivars().send(WebViewEvent::LoadFailed(
                    error.localizedDescription().to_string(),
                ));
            }
        }

        #[unsafe(method(webViewWebContentProcessDidTerminate:))]
        fn web_content_process_did_terminate(&self, _: &WKWebView) {
            self.ivars().send(WebViewEvent::ProcessTerminated);
        }

        #[unsafe(method(webView:decidePolicyForNavigationAction:decisionHandler:))]
        fn decide_action_policy(
            &self,
            _: &WKWebView,
            action: &WKNavigationAction,
            decide: &DynBlock<dyn Fn(WKNavigationActionPolicy)>,
        ) {
            // SAFETY: WebKit passes live objects on the main thread.
            let is_download = unsafe { action.shouldPerformDownload() };
            decide.call((if is_download {
                WKNavigationActionPolicy::Download
            } else {
                WKNavigationActionPolicy::Allow
            },));
        }

        #[unsafe(method(webView:decidePolicyForNavigationResponse:decisionHandler:))]
        fn decide_response_policy(
            &self,
            _: &WKWebView,
            response: &WKNavigationResponse,
            decide: &DynBlock<dyn Fn(WKNavigationResponsePolicy)>,
        ) {
            // SAFETY: WebKit passes live objects on the main thread, and the
            // header is only read from a response that has headers.
            let is_download = unsafe {
                let http_response = response.response();
                let is_attachment =
                    http_response.respondsToSelector(objc2::sel!(valueForHTTPHeaderField:)) && {
                        let disposition: Option<Retained<NSString>> = msg_send![
                            &*http_response,
                            valueForHTTPHeaderField: &*NSString::from_str("Content-Disposition")
                        ];
                        disposition.is_some_and(|disposition| {
                            disposition
                                .to_string()
                                .to_ascii_lowercase()
                                .starts_with("attachment")
                        })
                    };
                is_attachment || !response.canShowMIMEType()
            };
            decide.call((if is_download {
                WKNavigationResponsePolicy::Download
            } else {
                WKNavigationResponsePolicy::Allow
            },));
        }

        #[unsafe(method(webView:navigationAction:didBecomeDownload:))]
        fn action_became_download(
            &self,
            _: &WKWebView,
            _: &WKNavigationAction,
            download: &WKDownload,
        ) {
            self.follow_download(download);
        }

        #[unsafe(method(webView:navigationResponse:didBecomeDownload:))]
        fn response_became_download(
            &self,
            _: &WKWebView,
            _: &WKNavigationResponse,
            download: &WKDownload,
        ) {
            self.follow_download(download);
        }
    }

    // SAFETY: The methods match the protocol's signatures.
    unsafe impl WKDownloadDelegate for WebViewDelegate {
        #[unsafe(method(download:decideDestinationUsingResponse:suggestedFilename:completionHandler:))]
        fn decide_destination(
            &self,
            download: &WKDownload,
            _: &NSURLResponse,
            suggested_name: &NSString,
            decide: &DynBlock<dyn Fn(*mut NSURL)>,
        ) {
            let folder = paths::home_dir().join("Downloads");
            let path = free_download_path(&folder, &suggested_name.to_string());
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut downloads = self.ivars().downloads.borrow_mut();
            for (candidate, download_name) in downloads.iter_mut() {
                if std::ptr::eq(&**candidate, download) {
                    *download_name = name.clone();
                }
            }
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            decide.call((Retained::as_ptr(&url).cast_mut(),));
        }

        #[unsafe(method(downloadDidFinish:))]
        fn download_did_finish(&self, download: &WKDownload) {
            let state = self.ivars();
            if let Some(name) = state.finish_download(download) {
                state.send(WebViewEvent::Downloaded(name));
            }
        }

        #[unsafe(method(download:didFailWithError:resumeData:))]
        fn download_did_fail(&self, download: &WKDownload, error: &NSError, _: Option<&NSData>) {
            let state = self.ivars();
            state.finish_download(download);
            state.send(WebViewEvent::DownloadFailed(
                error.localizedDescription().to_string(),
            ));
        }
    }

    // SAFETY: The methods match the protocol's signatures.
    unsafe impl WKUIDelegate for WebViewDelegate {
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn create_web_view(
            &self,
            web_view: &WKWebView,
            _: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            self.open_requested_window(web_view, action);
            None
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn run_alert(
            &self,
            web_view: &WKWebView,
            message: &NSString,
            _: &WKFrameInfo,
            done: &DynBlock<dyn Fn()>,
        ) {
            let done = done.copy();
            self.ask(web_view, message, None, false, move |_| done.call(()));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn run_confirm(
            &self,
            web_view: &WKWebView,
            message: &NSString,
            _: &WKFrameInfo,
            done: &DynBlock<dyn Fn(Bool)>,
        ) {
            let done = done.copy();
            self.ask(web_view, message, None, true, move |answer| {
                done.call((Bool::new(answer.is_some()),))
            });
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn run_prompt(
            &self,
            web_view: &WKWebView,
            message: &NSString,
            default_text: Option<&NSString>,
            _: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let done = done.copy();
            let default_text = default_text
                .map(|text| text.to_string())
                .unwrap_or_default();
            self.ask(
                web_view,
                message,
                Some(&default_text),
                true,
                move |answer| {
                    let answer = answer.map(|answer| NSString::from_str(&answer));
                    done.call((answer.as_ref().map_or(std::ptr::null_mut(), |answer| {
                        Retained::as_ptr(answer).cast_mut()
                    }),))
                },
            );
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn run_open_panel(
            &self,
            web_view: &WKWebView,
            parameters: &WKOpenPanelParameters,
            _: &WKFrameInfo,
            done: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let Some(window) = web_view.window() else {
                done.call((std::ptr::null_mut(),));
                return;
            };
            let panel = NSOpenPanel::openPanel(self.mtm());
            // SAFETY: WebKit passes live objects on the main thread.
            unsafe {
                panel.setAllowsMultipleSelection(parameters.allowsMultipleSelection());
                panel.setCanChooseDirectories(parameters.allowsDirectories());
            }
            panel.setCanChooseFiles(true);
            let done = done.copy();
            let completion = RcBlock::new({
                let panel = panel.clone();
                move |response: NSModalResponse| {
                    let urls = (response == NSModalResponseOK).then(|| panel.URLs());
                    done.call((urls.as_ref().map_or(std::ptr::null_mut(), |urls| {
                        Retained::as_ptr(urls).cast_mut()
                    }),));
                }
            });
            panel.beginSheetModalForWindow_completionHandler(&window, &completion);
        }
    }
);

impl WebViewDelegate {
    fn new(state: DelegateState, main_thread: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(main_thread).set_ivars(state);
        // SAFETY: NSObject's init takes no arguments.
        unsafe { msg_send![super(this), init] }
    }

    /// Pages of this machine open in place, so that they keep their login.
    fn open_requested_window(
        &self,
        web_view: &WKWebView,
        action: &WKNavigationAction,
    ) -> Option<()> {
        // SAFETY: WebKit passes live objects on the main thread.
        unsafe {
            let request = action.request();
            let url = request.URL()?.absoluteString()?.to_string();
            let parsed = Url::parse(&url).ok()?;
            match parsed.scheme() {
                "blob" | "data" => {
                    let delegate = self.retain();
                    web_view.startDownloadUsingRequest_completionHandler(
                        &request,
                        &RcBlock::new(move |download: NonNull<WKDownload>| {
                            delegate.follow_download(download.as_ref());
                        }),
                    );
                }
                "http" | "https" if crate::config::is_loopback(&parsed) => {
                    web_view.loadRequest(&request);
                }
                "http" | "https" | "mailto" | "tel" => {
                    self.ivars().send(WebViewEvent::OpenUrl(url));
                }
                _ => {}
            }
        }
        Some(())
    }

    fn follow_download(&self, download: &WKDownload) {
        self.ivars()
            .downloads
            .borrow_mut()
            .push((download.retain(), String::new()));
        // SAFETY: This is on the main thread. The download only holds its
        // delegate weakly.
        unsafe { download.setDelegate(Some(ProtocolObject::from_ref(self))) };
    }

    /// Answers with the text of the field, or an empty text without one, and
    /// with nothing when the question was cancelled.
    fn ask(
        &self,
        web_view: &WKWebView,
        message: &NSString,
        field_text: Option<&str>,
        can_cancel: bool,
        answer: impl Fn(Option<String>) + 'static,
    ) {
        // A page that is not shown has no window to ask in.
        let Some(window) = web_view.window() else {
            answer(None);
            return;
        };
        let main_thread = self.mtm();
        let alert = NSAlert::new(main_thread);
        alert.setMessageText(message);
        alert.addButtonWithTitle(&NSString::from_str(&t("OK")));
        if can_cancel {
            alert.addButtonWithTitle(&NSString::from_str(&t("Cancel")));
        }
        let field = field_text.map(|text| {
            let field = NSTextField::textFieldWithString(&NSString::from_str(text), main_thread);
            field.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(320., 24.)));
            alert.setAccessoryView(Some(&field));
            alert.window().setInitialFirstResponder(Some(&field));
            field
        });
        let completion = RcBlock::new(move |response: NSModalResponse| {
            answer((response == NSAlertFirstButtonReturn).then(|| {
                field
                    .as_ref()
                    .map(|field| field.stringValue().to_string())
                    .unwrap_or_default()
            }));
        });
        alert.beginSheetModalForWindow_completionHandler(&window, Some(&completion));
    }
}

/// A `WKWebView` shown in a GPUI window. Every use of WebKit stays in this file.
pub struct WebView {
    native_view: NativeView,
    web_view: Retained<WKWebView>,
    // WebKit only holds its delegates weakly.
    _delegate: Retained<WebViewDelegate>,
}

impl WebView {
    pub fn new(
        allowed_origin: Origin,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<(Self, mpsc::UnboundedReceiver<WebViewEvent>)> {
        let main_thread =
            MainThreadMarker::new().context("web views can only be created on the main thread")?;
        let (events, receiver) = mpsc::unbounded();
        let delegate = WebViewDelegate::new(
            DelegateState {
                events,
                allowed_origin,
                downloads: RefCell::default(),
            },
            main_thread,
        );

        // SAFETY: This is on the main thread, and the handler outlives the
        // call it is passed to because WebKit retains it.
        let web_view = unsafe {
            let configuration = WKWebViewConfiguration::new(main_thread);
            configuration
                .userContentController()
                .addScriptMessageHandler_name(
                    ProtocolObject::from_ref(&*delegate),
                    &NSString::from_str(MESSAGE_HANDLER),
                );
            let web_view = WKWebView::initWithFrame_configuration(
                WKWebView::alloc(main_thread),
                NSRect::ZERO,
                &configuration,
            );
            web_view.setNavigationDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            web_view.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            if web_view.respondsToSelector(objc2::sel!(setInspectable:)) {
                web_view.setInspectable(true);
            }
            web_view
        };

        // SAFETY: The pointer is a live web view that is in no view hierarchy.
        let native_view =
            unsafe { NativeView::new(NonNull::from(&*web_view).cast::<c_void>(), window, cx) }?;
        Ok((
            Self {
                native_view,
                web_view,
                _delegate: delegate,
            },
            receiver,
        ))
    }

    /// Gives the page a size to lay out in until it is first drawn, which does
    /// not happen while its window is out of sight.
    pub fn set_initial_size(&self, width: f32, height: f32) {
        self.web_view
            .setFrameSize(NSSize::new(width.into(), height.into()));
    }

    pub fn native_view(&self) -> &NativeView {
        &self.native_view
    }

    pub fn round_corners(&self, radius: f64) {
        // SAFETY: As in `open`. The view has a layer once it wants one, and
        // these are documented properties of `CALayer`.
        unsafe {
            let _: () = msg_send![&*self.web_view, setWantsLayer: true];
            let layer: Option<Retained<AnyObject>> = msg_send![&*self.web_view, layer];
            if let Some(layer) = layer {
                let _: () = msg_send![&*layer, setCornerRadius: radius];
                let _: () = msg_send![&*layer, setMasksToBounds: true];
            }
        }
    }

    /// Draws the page smaller or larger. Its layout sees the size of the view
    /// divided by the zoom.
    pub fn set_page_zoom(&self, zoom: f64) {
        // SAFETY: As in `open`.
        unsafe { self.web_view.setPageZoom(zoom) };
    }

    /// Replaces the script that runs before the scripts of every page.
    pub fn set_document_start_script(&self, script: &str) {
        // SAFETY: The web view is only reachable from the main thread.
        unsafe {
            let controller = self.web_view.configuration().userContentController();
            controller.removeAllUserScripts();
            let script = WKUserScript::initWithSource_injectionTime_forMainFrameOnly(
                WKUserScript::alloc(self.web_view.mtm()),
                &NSString::from_str(script),
                WKUserScriptInjectionTime::AtDocumentStart,
                true,
            );
            controller.addUserScript(&script);
        }
    }

    pub fn open(&self, url: &Url) -> Result<()> {
        let url = NSURL::URLWithString(&NSString::from_str(url.as_str()))
            .context("the preview address is invalid")?;
        // SAFETY: The web view is only reachable from the main thread.
        unsafe {
            self.web_view
                .loadRequest(&NSURLRequest::requestWithURL(&url))
        };
        Ok(())
    }

    /// Opens a page that may only read files beside it.
    pub fn open_file(&self, directory: &Path, name: &str) {
        let file_url =
            |path: &Path| NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        // SAFETY: As in `open`.
        unsafe {
            self.web_view.loadFileURL_allowingReadAccessToURL(
                &file_url(&directory.join(name)),
                &file_url(directory),
            )
        };
    }

    /// Loads an address again even when only its fragment differs from the
    /// current one, which on its own would not leave the page.
    pub fn reopen(&self, url: &Url) -> Result<()> {
        if !self.shows_page_of(url) {
            return self.open(url);
        }
        let address = serde_json::to_string(url.as_str())?;
        let script = format!("history.replaceState(history.state,'',{address});location.reload()");
        // SAFETY: As in `open`.
        unsafe {
            self.web_view
                .evaluateJavaScript_completionHandler(&NSString::from_str(&script), None)
        };
        Ok(())
    }

    fn shows_page_of(&self, url: &Url) -> bool {
        // SAFETY: As in `open`.
        let current = unsafe { self.web_view.URL() }
            .and_then(|url| url.absoluteString())
            .and_then(|url| Url::parse(&url.to_string()).ok());
        current.is_some_and(|current| current.origin() == url.origin())
    }

    /// Evaluates a JavaScript expression and returns its value.
    pub fn evaluate(
        &self,
        expression: &str,
    ) -> impl Future<Output = Result<Value>> + 'static + use<> {
        let script = format!(
            "(()=>{{try{{return JSON.stringify({{result:({expression})??null}})}}\
             catch(error){{return JSON.stringify({{error:String(error?.message||error)}})}}}})()"
        );
        let (completion, receiver) = text_completion();
        // SAFETY: As in `open`. WebKit copies the block.
        unsafe {
            self.web_view.evaluateJavaScript_completionHandler(
                &NSString::from_str(&script),
                Some(&completion),
            )
        };
        async move { parse_reply(&receiver.await.context("the page was closed")??) }
    }

    /// Runs the body of an async function in the page and returns its result.
    pub fn call(
        &self,
        body: &str,
    ) -> Result<impl Future<Output = Result<Value>> + 'static + use<>> {
        let main_thread =
            MainThreadMarker::new().context("web views only run on the main thread")?;
        let script = format!(
            "try{{return JSON.stringify({{result:(await(async()=>{{{body}\n}})())??null}})}}\
             catch(error){{return JSON.stringify({{error:String(error?.message||error)}})}}"
        );
        let (completion, receiver) = text_completion();
        // SAFETY: As in `open`. There are no arguments, and WebKit copies the
        // block.
        unsafe {
            self.web_view
                .callAsyncJavaScript_arguments_inFrame_inContentWorld_completionHandler(
                    &NSString::from_str(&script),
                    None,
                    None,
                    &WKContentWorld::pageWorld(main_thread),
                    Some(&completion),
                )
        };
        Ok(async move { parse_reply(&receiver.await.context("the page was closed")??) })
    }

    /// Draws what the page shows as a PNG image.
    pub fn take_snapshot(
        &self,
        width: Option<f64>,
    ) -> Result<impl Future<Output = Result<Vec<u8>>> + 'static + use<>> {
        let main_thread =
            MainThreadMarker::new().context("web views only run on the main thread")?;
        let (sender, receiver) = oneshot::channel();
        let sender = Cell::new(Some(sender));
        let completion = RcBlock::new(move |image: *mut NSImage, error: *mut NSError| {
            // SAFETY: WebKit passes either null or an object that lives for
            // the duration of the call.
            let result = unsafe {
                if let Some(error) = error.as_ref() {
                    Err(anyhow!("{}", error.localizedDescription()))
                } else {
                    image
                        .as_ref()
                        .and_then(|image| image.TIFFRepresentation())
                        .and_then(|data| NSBitmapImageRep::imageRepWithData(&data))
                        .and_then(|image| {
                            image.representationUsingType_properties(
                                NSBitmapImageFileType::PNG,
                                &NSDictionary::new(),
                            )
                        })
                        .map(|data| data.to_vec())
                        .context("the page could not be drawn")
                }
            };
            if let Some(sender) = sender.take() {
                // The caller may have stopped waiting.
                sender.send(result).ok();
            }
        });
        // SAFETY: As in `open`. WebKit copies the block.
        unsafe {
            let configuration = WKSnapshotConfiguration::new(main_thread);
            let width = width.map(NSNumber::new_f64);
            configuration.setSnapshotWidth(width.as_deref());
            self.web_view
                .takeSnapshotWithConfiguration_completionHandler(Some(&configuration), &completion);
        }
        Ok(async move { receiver.await.context("the page was closed")? })
    }
}

type Completion = RcBlock<dyn Fn(*mut AnyObject, *mut NSError)>;

/// Receives the text that a script returned.
fn text_completion() -> (Completion, oneshot::Receiver<Result<String>>) {
    let (sender, receiver) = oneshot::channel();
    let sender = Cell::new(Some(sender));
    let completion = RcBlock::new(move |value: *mut AnyObject, error: *mut NSError| {
        // SAFETY: WebKit passes either null or an object that lives for
        // the duration of the call.
        let result = unsafe {
            if let Some(error) = error.as_ref() {
                Err(anyhow!("{}", error.localizedDescription()))
            } else {
                value
                    .as_ref()
                    .and_then(|value| value.downcast_ref::<NSString>())
                    .map(|value| value.to_string())
                    .context("the page returned no value")
            }
        };
        if let Some(sender) = sender.take() {
            // The caller may have stopped waiting.
            sender.send(result).ok();
        }
    });
    (completion, receiver)
}

impl Drop for WebView {
    fn drop(&mut self) {
        // SAFETY: As in `open`. The content controller holds the message
        // handler strongly until it is removed.
        unsafe {
            self.web_view.stopLoading();
            self.web_view.setNavigationDelegate(None);
            self.web_view.setUIDelegate(None);
            self.web_view
                .configuration()
                .userContentController()
                .removeScriptMessageHandlerForName(&NSString::from_str(MESSAGE_HANDLER));
        }
    }
}

fn free_download_path(folder: &Path, suggested_name: &str) -> PathBuf {
    let name = Path::new(suggested_name)
        .file_name()
        .unwrap_or("download".as_ref());
    let first = folder.join(name);
    if !first.exists() {
        return first;
    }
    let stem = first
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = first
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    (1..)
        .map(|index| folder.join(format!("{stem} ({index}){extension}")))
        .find(|path| !path.exists())
        .unwrap_or(first)
}

fn parse_reply(reply: &str) -> Result<Value> {
    #[derive(Deserialize)]
    struct Reply {
        #[serde(default)]
        result: Value,
        error: Option<String>,
    }
    let reply: Reply = serde_json::from_str(reply)?;
    match reply.error {
        Some(error) => Err(anyhow!(error)),
        None => Ok(reply.result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_errors_become_errors() -> Result<()> {
        assert_eq!(
            parse_reply(r#"{"result":{"id":1}}"#)?,
            serde_json::json!({ "id": 1 })
        );
        assert!(parse_reply(r#"{"error":"missing"}"#).is_err());
        Ok(())
    }

    #[test]
    fn downloads_do_not_replace_files() -> Result<()> {
        let folder = std::env::temp_dir().join(format!("launcher_download_{}", std::process::id()));
        std::fs::create_dir_all(&folder)?;
        std::fs::write(folder.join("report.json"), "")?;
        let used = free_download_path(&folder, "report.json");
        let outside = free_download_path(&folder, "../secret.json");
        std::fs::remove_dir_all(&folder)?;
        assert_eq!(used, folder.join("report (1).json"));
        assert_eq!(outside, folder.join("secret.json"));
        Ok(())
    }
}
