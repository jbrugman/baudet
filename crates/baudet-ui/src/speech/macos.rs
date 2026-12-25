use super::{EventSender, SpeechEvent};
use baudet_i18n::{Key, Texts};
use block2::RcBlock;
use egui::Context;
use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, sel};
use objc2_foundation::NSString;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, TryRecvError};
use std::sync::{Arc, Once};

extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
}

const RTLD_LAZY: c_int = 1;
const AUTHORIZED: isize = 3;
const NOT_DETERMINED: isize = 0;

struct SendPtr(*const AnyObject);
unsafe impl Send for SendPtr {}

struct Session {
    engine: Retained<AnyObject>,
    input: Retained<AnyObject>,
    request: Retained<AnyObject>,
    _task: Retained<AnyObject>,
    _tap: RcBlock<dyn Fn(*const AnyObject, *const AnyObject)>,
    _result: RcBlock<dyn Fn(*const AnyObject, *const AnyObject)>,
}

pub(crate) struct Recorder {
    events: EventSender,
    generation: Arc<AtomicU64>,
    stopping: Arc<AtomicBool>,
    supported: bool,
    pending_auth: bool,
    auth_result: Option<mpsc::Receiver<bool>>,
    repaint: Option<Context>,
    _auth_block: Option<RcBlock<dyn Fn(isize)>>,
    session: Option<Session>,
}

fn framework_class(name: &'static CStr) -> Option<&'static AnyClass> {
    static LOAD: Once = Once::new();
    LOAD.call_once(|| unsafe {
        dlopen(c"/System/Library/Frameworks/Speech.framework/Speech".as_ptr(), RTLD_LAZY);
        dlopen(c"/System/Library/Frameworks/AVFAudio.framework/AVFAudio".as_ptr(), RTLD_LAZY);
    });
    AnyClass::get(name)
}

fn classes() -> Option<(&'static AnyClass, &'static AnyClass, &'static AnyClass)> {
    let recognizer = framework_class(c"SFSpeechRecognizer")?;
    let request = framework_class(c"SFSpeechAudioBufferRecognitionRequest")?;
    let engine = framework_class(c"AVAudioEngine")?;
    Some((recognizer, request, engine))
}

fn ns_locale(identifier: &str) -> Option<Retained<AnyObject>> {
    let locale_class = framework_class(c"NSLocale")?;
    let identifier = NSString::from_str(identifier);
    let allocated: Allocated<AnyObject> = unsafe { msg_send![locale_class, alloc] };
    unsafe { msg_send![allocated, initWithLocaleIdentifier: &*identifier] }
}

fn authorization_status() -> Option<isize> {
    let (recognizer, _, _) = classes()?;
    Some(unsafe { msg_send![recognizer, authorizationStatus] })
}

fn has_usage_descriptions() -> bool {
    let Some(bundle_class) = framework_class(c"NSBundle") else { return false };
    let Some(bundle): Option<Retained<AnyObject>> = (unsafe { msg_send![bundle_class, mainBundle] }) else {
        return false;
    };
    for key in [c"NSMicrophoneUsageDescription", c"NSSpeechRecognitionUsageDescription"] {
        let key = NSString::from_str(key.to_str().expect("usage description key is ASCII"));
        let value: *mut AnyObject = unsafe { msg_send![&*bundle, objectForInfoDictionaryKey: &*key] };
        if value.is_null() {
            return false;
        }
    }
    true
}

impl Recorder {
    pub(crate) fn supported_locale_ids() -> Vec<String> {
        let Some(recognizer_class) = framework_class(c"SFSpeechRecognizer") else { return Vec::new() };
        let set: Option<Retained<AnyObject>> = unsafe { msg_send![recognizer_class, supportedLocales] };
        let Some(set) = set else { return Vec::new() };
        let array: Option<Retained<AnyObject>> = unsafe { msg_send![&*set, allObjects] };
        let Some(array) = array else { return Vec::new() };
        let count: usize = unsafe { msg_send![&*array, count] };
        let mut ids = Vec::with_capacity(count);
        for index in 0..count {
            let locale: Option<Retained<AnyObject>> = unsafe { msg_send![&*array, objectAtIndex: index] };
            if let Some(locale) = locale {
                let id: Option<Retained<NSString>> = unsafe { msg_send![&*locale, localeIdentifier] };
                if let Some(id) = id {
                    ids.push(id.to_string());
                }
            }
        }
        ids
    }

    pub(crate) fn new(events: EventSender) -> Self {
        let supported = has_usage_descriptions() && matches!(authorization_status(), Some(NOT_DETERMINED | AUTHORIZED));
        Self {
            events,
            generation: Arc::new(AtomicU64::new(0)),
            stopping: Arc::new(AtomicBool::new(false)),
            supported,
            pending_auth: false,
            auth_result: None,
            repaint: None,
            _auth_block: None,
            session: None,
        }
    }

    pub(crate) fn supported(&self) -> bool {
        self.supported
    }

    pub(crate) fn set_generation(&mut self, generation: u64) {
        self.generation.store(generation, Ordering::Relaxed);
    }

    pub(crate) fn start(&mut self, ctx: &Context, locale: Option<&str>) -> Result<(), String> {
        self.repaint = Some(ctx.clone());
        match authorization_status() {
            Some(AUTHORIZED) => self.begin(locale),
            Some(NOT_DETERMINED) => {
                let (recognizer, _, _) = classes().ok_or_else(|| Texts::get(Key::SpeechUnavailable).to_owned())?;
                let (tx, rx) = mpsc::channel();
                let repaint = ctx.clone();
                let block = RcBlock::new(move |status: isize| {
                    let _ = tx.send(status == AUTHORIZED);
                    repaint.request_repaint();
                });
                unsafe {
                    let _: () = msg_send![recognizer, requestAuthorization: &*block];
                }
                self.auth_result = Some(rx);
                self._auth_block = Some(block);
                self.pending_auth = true;
                Ok(())
            }
            _ => Err(Texts::get(Key::SpeechPermissionDenied).to_owned()),
        }
    }

    pub(crate) fn stop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        let Some(session) = self.session.take() else { return };
        unsafe {
            let _: () = msg_send![&*session.engine, stop];
            let _: () = msg_send![&*session.input, removeTapOnBus: 0_usize];
            let _: () = msg_send![&*session.request, endAudio];
        }
    }

    pub(crate) fn pump(&mut self, locale: Option<&str>) {
        if !self.pending_auth {
            return;
        }
        let result = self.auth_result.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(granted) => Some(granted),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(false),
        });
        let Some(granted) = result else { return };
        self.pending_auth = false;
        self.auth_result = None;
        self._auth_block = None;
        let generation = self.generation.load(Ordering::Relaxed);
        let repaint = self.repaint.clone();
        let outcome =
            if granted { self.begin(locale).err() } else { Some(Texts::get(Key::SpeechPermissionDenied).to_owned()) };
        if let Some(error) = outcome {
            let _ = self.events.send((generation, SpeechEvent::Error(error)));
            if let Some(ctx) = repaint {
                ctx.request_repaint();
            }
        }
    }

    fn begin(&mut self, locale: Option<&str>) -> Result<(), String> {
        self.stop();
        let unavailable = || Texts::get(Key::SpeechUnavailable).to_owned();
        let (recognizer_class, request_class, engine_class) = classes().ok_or_else(unavailable)?;
        let ns_locale = locale.and_then(ns_locale);
        let recognizer: Option<Retained<AnyObject>> = unsafe {
            let allocated: Allocated<AnyObject> = msg_send![recognizer_class, alloc];
            if let Some(ns_locale) = ns_locale {
                let initialized: Option<Retained<AnyObject>> = msg_send![allocated, initWithLocale: &*ns_locale];
                initialized
            } else {
                let initialized: Option<Retained<AnyObject>> = msg_send![allocated, init];
                initialized
            }
        }
        .or_else(|| unsafe { msg_send![recognizer_class, new] });
        let recognizer = recognizer.ok_or_else(unavailable)?;
        let available: bool = unsafe { msg_send![&*recognizer, isAvailable] };
        if !available {
            return Err(unavailable());
        }

        let request: Option<Retained<AnyObject>> = unsafe { msg_send![request_class, new] };
        let request = request.ok_or_else(unavailable)?;
        unsafe {
            let _: () = msg_send![&*request, setShouldReportPartialResults: true];
            let adds_punctuation: bool = msg_send![&*request, respondsToSelector: sel!(setAddsPunctuation:)];
            if adds_punctuation {
                let _: () = msg_send![&*request, setAddsPunctuation: true];
            }
        }

        let engine: Option<Retained<AnyObject>> = unsafe { msg_send![engine_class, new] };
        let engine = engine.ok_or_else(unavailable)?;
        let input: Option<Retained<AnyObject>> = unsafe { msg_send![&*engine, inputNode] };
        let input = input.ok_or_else(unavailable)?;
        let format: Option<Retained<AnyObject>> = unsafe { msg_send![&*input, outputFormatForBus: 0_usize] };
        let format = format.ok_or_else(unavailable)?;

        let events = self.events.clone();
        let generation = self.generation.load(Ordering::Relaxed);
        let stopping = Arc::clone(&self.stopping);
        let repaint = self.repaint.clone();
        let finished = Arc::new(AtomicBool::new(false));
        let finish_block = finished.clone();
        let result = RcBlock::new(move |speech_result: *const AnyObject, error: *const AnyObject| {
            let stopped = stopping.load(Ordering::Relaxed);
            let mut changed = false;
            if !error.is_null() {
                let code: isize = unsafe { msg_send![&*error, code] };
                if !(stopped || code == 301 || code == 1110) {
                    let _ = events.send((generation, SpeechEvent::Error(Texts::get(Key::SpeechFailed).to_owned())));
                    changed = true;
                }
            } else if !speech_result.is_null() {
                let responds: bool = unsafe { msg_send![&*speech_result, respondsToSelector: sel!(bestTranscription)] };
                if responds {
                    let best: Option<Retained<AnyObject>> = unsafe { msg_send![&*speech_result, bestTranscription] };
                    if let Some(transcription) = best {
                        let responds: bool =
                            unsafe { msg_send![&*transcription, respondsToSelector: sel!(formattedString)] };
                        if responds {
                            let text: Option<Retained<NSString>> =
                                unsafe { msg_send![&*transcription, formattedString] };
                            if let Some(text) = text {
                                let _ = events.send((generation, SpeechEvent::Transcript(text.to_string())));
                                changed = true;
                            }
                        }
                    }
                }
            }
            if stopped && !finish_block.swap(true, Ordering::Relaxed) {
                let _ = events.send((generation, SpeechEvent::Finished));
                changed = true;
            }
            if changed {
                if let Some(ctx) = &repaint {
                    ctx.request_repaint();
                }
            }
        });
        let task: Option<Retained<AnyObject>> =
            unsafe { msg_send![&*recognizer, recognitionTaskWithRequest: &*request, resultHandler: &*result] };
        let task = task.ok_or_else(|| Texts::get(Key::SpeechFailed).to_owned())?;

        let request_ptr = SendPtr(&*request);
        let tap = RcBlock::new(move |buffer: *const AnyObject, _when: *const AnyObject| unsafe {
            let _: () = msg_send![request_ptr.0, appendAudioPCMBuffer: buffer];
        });
        self.stopping.store(false, Ordering::Relaxed);
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let started: bool = unsafe {
            let _: () =
                msg_send![&*input, installTapOnBus: 0_usize, bufferSize: 1024_u32, format: &*format, block: &*tap];
            let _: () = msg_send![&*engine, prepare];
            msg_send![&*engine, startAndReturnError: &mut error]
        };
        if !started {
            unsafe {
                let _: () = msg_send![&*input, removeTapOnBus: 0_usize];
                let _: () = msg_send![&*task, cancel];
            }
            return Err(Texts::get(Key::SpeechFailed).to_owned());
        }
        self.session = Some(Session { engine, input, request, _task: task, _tap: tap, _result: result });
        Ok(())
    }
}
