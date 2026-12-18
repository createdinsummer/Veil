//! settings 分类的 HTTP 入口。仅将已校验的参数传给对应服务，成功响应保持 v1 外层格式。
use super::{Routes, success};
use crate::api::{Mode, Outcome, endpoint};
use veil_protocol::params::*;
use veil_service::{VeilService, settings as api};

pub(super) fn routes() -> Routes {
    Routes::new()
        .route(SETTINGS_GET, endpoint(Mode::Regular, get))
        .route(SETTINGS_SET, endpoint(Mode::Regular, set))
        .route(SETTINGS_SYSTEM, endpoint(Mode::Regular, system))
        .route(SETTINGS_SUMMARY, endpoint(Mode::Command, summary))
        .route(SETTINGS_PATH, endpoint(Mode::Command, path))
        .route(
            SETTINGS_HINT_LEVEL_GET,
            endpoint(Mode::Command, hint_level_get),
        )
        .route(
            SETTINGS_HINT_LEVEL_SET,
            endpoint(Mode::Command, hint_level_set),
        )
        .route(
            SETTINGS_SHOULD_SHOW_HINT,
            endpoint(Mode::Command, should_show_hint),
        )
}

fn get(service: &VeilService, input: Key) -> Outcome {
    Ok(success(api::get::execute(service, &input.key)?))
}

fn set(service: &VeilService, input: SetPreference) -> Outcome {
    Ok(success(api::set::execute(
        service,
        &input.key,
        &input.value,
    )?))
}

fn system(service: &VeilService, input: Key) -> Outcome {
    Ok(success(api::system::execute(service, &input.key)?))
}

fn summary(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(api::summary::execute(service)?))
}

fn path(service: &VeilService, _: Empty) -> Outcome {
    Ok(success(api::path::execute(service)?))
}

fn hint_level_get(service: &VeilService, input: EffectiveHintLevel) -> Outcome {
    Ok(success(api::hint_level::get(
        service,
        input.override_value.as_deref(),
    )?))
}

fn hint_level_set(service: &VeilService, input: SetHintLevel) -> Outcome {
    Ok(success(api::hint_level::set(service, &input.level)?))
}

fn should_show_hint(service: &VeilService, input: ShouldShowHint) -> Outcome {
    Ok(success(api::should_show_hint::execute(
        service,
        input.kind,
        input.override_value.as_deref(),
    )?))
}
