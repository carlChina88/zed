//! WebKit refuses to locate pages of an embedding app, so the app locates
//! itself and passes the result on.

use anyhow::{Context as _, Result};
use futures::channel::mpsc::{self, UnboundedSender};
use futures::{FutureExt as _, StreamExt as _};
use gpui::AsyncApp;
use i18n::t;
use objc2::{
    AnyThread as _, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::Retained, runtime::ProtocolObject,
};
use objc2_core_location::{
    CLAuthorizationStatus, CLLocation, CLLocationManager, CLLocationManagerDelegate,
    kCLLocationAccuracyBest, kCLLocationAccuracyHundredMeters,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

const PERMISSION_DENIED: u8 = 1;
const POSITION_UNAVAILABLE: u8 = 2;
const TIMEOUT: u8 = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationRequest {
    #[serde(default)]
    enable_high_accuracy: bool,
    timeout: Option<f64>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class does not
    // implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = UnboundedSender<Value>]
    struct LocationDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for LocationDelegate {}

    // SAFETY: The methods match the protocol's signatures.
    unsafe impl CLLocationManagerDelegate for LocationDelegate {
        #[unsafe(method(locationManager:didUpdateLocations:))]
        fn did_update_locations(&self, _: &CLLocationManager, locations: &NSArray<CLLocation>) {
            if let Some(location) = locations.lastObject()
                // SAFETY: Reading a property of a live object.
                && unsafe { location.horizontalAccuracy() } >= 0.
            {
                self.send(position(&location));
            }
        }

        #[unsafe(method(locationManagerDidChangeAuthorization:))]
        fn did_change_authorization(&self, manager: &CLLocationManager) {
            // SAFETY: The manager calls this on the main thread.
            match unsafe { manager.authorizationStatus() } {
                CLAuthorizationStatus::NotDetermined => {}
                CLAuthorizationStatus::Denied | CLAuthorizationStatus::Restricted => {
                    self.send(denied());
                }
                // SAFETY: As above.
                _ => unsafe { manager.requestLocation() },
            }
        }

        #[unsafe(method(locationManager:didFailWithError:))]
        fn did_fail(&self, manager: &CLLocationManager, error: &NSError) {
            // The user is still being asked, and the answer is reported above.
            // SAFETY: The manager calls this on the main thread.
            if unsafe { manager.authorizationStatus() } == CLAuthorizationStatus::NotDetermined {
                return;
            }
            // The manager keeps trying after this one.
            const LOCATION_UNKNOWN: isize = 0;
            const DENIED: isize = 1;
            let code = match error.code() {
                LOCATION_UNKNOWN => return,
                DENIED => PERMISSION_DENIED,
                _ => POSITION_UNAVAILABLE,
            };
            self.send(failure(code, &error.localizedDescription().to_string()));
        }
    }
);

impl LocationDelegate {
    fn send(&self, result: Value) {
        if self.ivars().unbounded_send(result).is_err() {
            log::debug!("project preview: the location is no longer needed");
        }
    }
}

/// Resolves to what the page's `getCurrentPosition` reports.
pub async fn locate(request: LocationRequest, cx: &AsyncApp) -> Result<Value> {
    let main_thread = MainThreadMarker::new().context("locating requires the main thread")?;
    let (sender, mut results) = mpsc::unbounded();
    let delegate = LocationDelegate::alloc(main_thread).set_ivars(sender);
    // SAFETY: Initializes the freshly allocated object with NSObject's init.
    let delegate: Retained<LocationDelegate> = unsafe { msg_send![super(delegate), init] };
    // SAFETY: The manager is used on the main thread only, and the delegate,
    // which it doesn't retain, outlives it.
    let manager = unsafe {
        let manager = CLLocationManager::init(CLLocationManager::alloc());
        manager.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        manager.setDesiredAccuracy(if request.enable_high_accuracy {
            kCLLocationAccuracyBest
        } else {
            kCLLocationAccuracyHundredMeters
        });
        manager.requestWhenInUseAuthorization();
        manager
    };

    let timeout = request.timeout.unwrap_or(30_000.).clamp(1_000., 60_000.);
    let mut timer = cx
        .background_executor()
        .timer(Duration::from_millis(timeout as u64))
        .fuse();
    let result = futures::select_biased! {
        result = results.next() => result.context("the location manager stopped")?,
        _ = timer => failure(TIMEOUT, &t("Timed out waiting for the location")),
    };
    // SAFETY: Both calls are made on the main thread on a live object.
    unsafe {
        manager.stopUpdatingLocation();
        manager.setDelegate(None);
    }
    Ok(result)
}

fn denied() -> Value {
    failure(
        PERMISSION_DENIED,
        &t("Location access is turned off for this app in System Settings"),
    )
}

fn failure(code: u8, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

fn position(location: &CLLocation) -> Value {
    // Negative numbers stand for unknown values.
    let known = |value: f64| (value >= 0.).then_some(value);
    // SAFETY: These read properties of a live object.
    unsafe {
        let coordinate = location.coordinate();
        json!({
            "coords": {
                "latitude": coordinate.latitude,
                "longitude": coordinate.longitude,
                "accuracy": location.horizontalAccuracy(),
                "altitude": location.altitude(),
                "altitudeAccuracy": known(location.verticalAccuracy()),
                "heading": known(location.course()),
                "speed": known(location.speed()),
            },
            "timestamp": location.timestamp().timeIntervalSince1970() * 1000.,
        })
    }
}
