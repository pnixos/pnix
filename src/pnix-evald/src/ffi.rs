#![allow(non_camel_case_types)]

use std::ffi::{c_char, c_int, c_uint, c_void};

macro_rules! opaque {
    ($($name:ident),*) => {
        $(#[repr(C)] pub struct $name { _private: [u8; 0] })*
    };
}

opaque!(
    nix_c_context,
    Store,
    EvalState,
    nix_value,
    nix_eval_state_builder,
    nix_fetchers_settings,
    nix_flake_settings,
    nix_flake_reference_parse_flags,
    nix_flake_reference,
    nix_flake_lock_flags,
    nix_locked_flake,
    StorePath
);

pub type nix_err = c_int;
pub const NIX_OK: nix_err = 0;

pub type nix_get_string_callback =
    unsafe extern "C" fn(start: *const c_char, n: c_uint, user_data: *mut c_void);

unsafe extern "C" {
    pub fn nix_c_context_create() -> *mut nix_c_context;
    pub fn nix_c_context_free(context: *mut nix_c_context);
    pub fn nix_err_msg(
        context: *mut nix_c_context,
        read: *const nix_c_context,
        n: *mut c_uint,
    ) -> *const c_char;
    pub fn nix_clear_err(context: *mut nix_c_context);

    pub fn nix_libutil_init(context: *mut nix_c_context) -> nix_err;
    pub fn nix_libstore_init(context: *mut nix_c_context) -> nix_err;
    pub fn nix_libexpr_init(context: *mut nix_c_context) -> nix_err;
    pub fn nix_gc_now();
    pub fn nix_setting_set(
        context: *mut nix_c_context,
        key: *const c_char,
        value: *const c_char,
    ) -> nix_err;

    pub fn nix_store_open(
        context: *mut nix_c_context,
        uri: *const c_char,
        params: *mut *mut *const c_char,
    ) -> *mut Store;

    pub fn nix_eval_state_builder_new(
        context: *mut nix_c_context,
        store: *mut Store,
    ) -> *mut nix_eval_state_builder;
    pub fn nix_eval_state_builder_load(
        context: *mut nix_c_context,
        builder: *mut nix_eval_state_builder,
    ) -> nix_err;
    pub fn nix_eval_state_build(
        context: *mut nix_c_context,
        builder: *mut nix_eval_state_builder,
    ) -> *mut EvalState;

    pub fn nix_value_decref(context: *mut nix_c_context, value: *mut nix_value) -> nix_err;
    pub fn nix_get_string(
        context: *mut nix_c_context,
        value: *const nix_value,
        callback: nix_get_string_callback,
        user_data: *mut c_void,
    ) -> nix_err;
    pub fn nix_get_attr_byname(
        context: *mut nix_c_context,
        value: *const nix_value,
        state: *mut EvalState,
        name: *const c_char,
    ) -> *mut nix_value;

    pub fn nix_fetchers_settings_new(context: *mut nix_c_context) -> *mut nix_fetchers_settings;
    pub fn nix_flake_settings_new(context: *mut nix_c_context) -> *mut nix_flake_settings;
    pub fn nix_flake_settings_add_to_eval_state_builder(
        context: *mut nix_c_context,
        settings: *mut nix_flake_settings,
        builder: *mut nix_eval_state_builder,
    ) -> nix_err;
    pub fn nix_flake_reference_parse_flags_new(
        context: *mut nix_c_context,
        settings: *mut nix_flake_settings,
    ) -> *mut nix_flake_reference_parse_flags;
    pub fn nix_flake_reference_parse_flags_free(flags: *mut nix_flake_reference_parse_flags);
    pub fn nix_flake_reference_parse_flags_set_base_directory(
        context: *mut nix_c_context,
        flags: *mut nix_flake_reference_parse_flags,
        base_directory: *const c_char,
        base_directory_len: usize,
    ) -> nix_err;
    pub fn nix_flake_reference_and_fragment_from_string(
        context: *mut nix_c_context,
        fetch_settings: *mut nix_fetchers_settings,
        flake_settings: *mut nix_flake_settings,
        parse_flags: *mut nix_flake_reference_parse_flags,
        str: *const c_char,
        str_len: usize,
        flake_reference_out: *mut *mut nix_flake_reference,
        fragment_callback: nix_get_string_callback,
        fragment_callback_user_data: *mut c_void,
    ) -> nix_err;
    pub fn nix_flake_reference_free(reference: *mut nix_flake_reference);
    pub fn nix_flake_lock_flags_new(
        context: *mut nix_c_context,
        settings: *mut nix_flake_settings,
    ) -> *mut nix_flake_lock_flags;
    pub fn nix_flake_lock_flags_free(flags: *mut nix_flake_lock_flags);
    pub fn nix_locked_flake_get_fingerprint(
        context: *mut nix_c_context,
        fetch_settings: *mut nix_fetchers_settings,
        state: *mut EvalState,
        locked: *mut nix_locked_flake,
        callback: nix_get_string_callback,
        user_data: *mut c_void,
    ) -> nix_err;
    pub fn nix_locked_flake_pnix_deps(
        context: *mut nix_c_context,
        fetch_settings: *mut nix_fetchers_settings,
        state: *mut EvalState,
        locked: *mut nix_locked_flake,
        callback: nix_get_string_callback,
        user_data: *mut c_void,
    ) -> nix_err;
    pub fn nix_locked_flake_pnix_ref(
        context: *mut nix_c_context,
        locked: *mut nix_locked_flake,
        callback: nix_get_string_callback,
        user_data: *mut c_void,
    ) -> nix_err;
    pub fn nix_pnix_keep_values() -> bool;
    pub fn nix_pnix_serve(
        context: *mut nix_c_context,
        state: *mut EvalState,
        locked: *mut nix_locked_flake,
        request: *const c_char,
        callback: nix_get_string_callback,
        user_data: *mut c_void,
    ) -> nix_err;
    pub fn nix_locked_flake_pnix_deps_hold(
        context: *mut nix_c_context,
        fetch_settings: *mut nix_fetchers_settings,
        state: *mut EvalState,
        locked: *mut nix_locked_flake,
        deps: *const c_char,
        holds: *mut bool,
    ) -> nix_err;
    pub fn nix_eval_state_pnix_record_reads(
        context: *mut nix_c_context,
        state: *mut EvalState,
    ) -> nix_err;
    pub fn nix_flake_lock_flags_add_input_override(
        context: *mut nix_c_context,
        flags: *mut nix_flake_lock_flags,
        input_path: *const c_char,
        flake_ref: *mut nix_flake_reference,
    ) -> nix_err;
    pub fn nix_locked_flake_read_path(
        context: *mut nix_c_context,
        locked: *mut nix_locked_flake,
        path: *const c_char,
        callback: nix_get_string_callback,
        user_data: *mut c_void,
    ) -> nix_err;
    pub fn nix_store_parse_path(
        context: *mut nix_c_context,
        store: *mut Store,
        path: *const c_char,
    ) -> *mut StorePath;
    pub fn nix_store_is_valid_path(
        context: *mut nix_c_context,
        store: *mut Store,
        path: *const StorePath,
    ) -> bool;
    pub fn nix_store_path_free(path: *mut StorePath);
    pub fn nix_flake_lock_flags_set_mode_check(
        context: *mut nix_c_context,
        flags: *mut nix_flake_lock_flags,
    ) -> nix_err;
    pub fn nix_flake_lock_flags_set_mode_virtual(
        context: *mut nix_c_context,
        flags: *mut nix_flake_lock_flags,
    ) -> nix_err;
    pub fn nix_flake_lock(
        context: *mut nix_c_context,
        fetch_settings: *mut nix_fetchers_settings,
        flake_settings: *mut nix_flake_settings,
        eval_state: *mut EvalState,
        flags: *mut nix_flake_lock_flags,
        reference: *mut nix_flake_reference,
    ) -> *mut nix_locked_flake;
    pub fn nix_locked_flake_free(locked: *mut nix_locked_flake);
    pub fn nix_locked_flake_get_output_attrs(
        context: *mut nix_c_context,
        settings: *mut nix_flake_settings,
        eval_state: *mut EvalState,
        locked: *mut nix_locked_flake,
    ) -> *mut nix_value;
}
