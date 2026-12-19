//! 通话领域模型。

use serde::{Deserialize, Serialize};

/// ModemManager / AT 口径下的通话状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallState {
    Dialing,
    Alerting,
    Incoming,
    Active,
    Held,
    Waiting,
    Terminated,
    Unknown,
}

impl CallState {
    /// ModemManager `MMCallState` 数值转换。
    pub fn from_mm(value: i32) -> Self {
        match value {
            1 => Self::Dialing,
            2 => Self::Alerting,
            3 => Self::Incoming,
            4 => Self::Active,
            5 => Self::Held,
            6 => Self::Waiting,
            7 => Self::Terminated,
            _ => Self::Unknown,
        }
    }

    /// AT+CLCC 状态数值转换。
    pub fn from_clcc(value: &str) -> Self {
        match value.trim() {
            "0" => Self::Active,
            "1" => Self::Held,
            "2" => Self::Dialing,
            "3" => Self::Alerting,
            "4" => Self::Incoming,
            "5" => Self::Waiting,
            _ => Self::Unknown,
        }
    }

    /// 从已经转成字符串的状态名还原（`modem_manager` 侧就是这么存的）。
    pub fn from_clcc_state_str(value: &str) -> Self {
        match value.trim() {
            "active" => Self::Active,
            "held" => Self::Held,
            "dialing" => Self::Dialing,
            "alerting" => Self::Alerting,
            "incoming" => Self::Incoming,
            "waiting" => Self::Waiting,
            "terminated" => Self::Terminated,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dialing => "dialing",
            Self::Alerting => "alerting",
            Self::Incoming => "incoming",
            Self::Active => "active",
            Self::Held => "held",
            Self::Waiting => "waiting",
            Self::Terminated => "terminated",
            Self::Unknown => "unknown",
        }
    }

    /// 是否占用话路（用于「是否已有通话」的快速判断）。
    pub fn is_live(&self) -> bool {
        matches!(
            self,
            Self::Dialing | Self::Alerting | Self::Incoming | Self::Active | Self::Held | Self::Waiting
        )
    }

    /// 是否已经接通过（用于通话时长计算）。
    pub fn is_connected(&self) -> bool {
        matches!(self, Self::Active | Self::Held)
    }

    /// 是否处于振铃待接听状态。
    pub fn is_ringing(&self) -> bool {
        matches!(self, Self::Incoming | Self::Waiting)
    }
}

impl Default for CallState {
    fn default() -> Self {
        Self::Unknown
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CallDirection {
    Incoming,
    Outgoing,
    Unknown,
}

impl CallDirection {
    pub fn from_mm(value: i32) -> Self {
        match value {
            1 => Self::Incoming,
            2 => Self::Outgoing,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
            Self::Unknown => "unknown",
        }
    }
}

impl Default for CallDirection {
    fn default() -> Self {
        Self::Unknown
    }
}

/// 单通电话的对外快照，字段与旧版 `/api/calls` 完全兼容。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallInfo {
    pub path: String,
    #[serde(default)]
    pub phone_number: String,
    pub state: String,
    pub direction: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_time: Option<String>,
    /// 通话已接通时长（秒）。仅在已接通时有意义。
    #[serde(default)]
    pub duration: u32,
    /// 是否为多方通话。
    #[serde(default)]
    pub multiparty: bool,
    /// 承载音频的内核设备（若由主机侧音频接管）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_port: Option<String>,
}

impl CallInfo {
    pub fn new(path: impl Into<String>, number: impl Into<String>, state: CallState, direction: CallDirection) -> Self {
        Self {
            path: path.into(),
            phone_number: number.into(),
            state: state.as_str().to_string(),
            direction: direction.as_str().to_string(),
            start_time: None,
            duration: 0,
            multiparty: false,
            audio_port: None,
        }
    }

    pub fn state_enum(&self) -> CallState {
        match self.state.as_str() {
            "dialing" => CallState::Dialing,
            "alerting" => CallState::Alerting,
            "incoming" => CallState::Incoming,
            "active" => CallState::Active,
            "held" => CallState::Held,
            "waiting" => CallState::Waiting,
            "terminated" => CallState::Terminated,
            _ => CallState::Unknown,
        }
    }

    /// 远端号码的可读展示，未知号码统一成「未知号码」。
    pub fn display_number(&self) -> &str {
        if self.phone_number.trim().is_empty() {
            "未知号码"
        } else {
            self.phone_number.as_str()
        }
    }
}

/// `/api/calls` 的响应体。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CallsPayload {
    pub calls: Vec<CallInfo>,
}

impl CallsPayload {
    pub fn new(mut calls: Vec<CallInfo>) -> Self {
        // 稳定排序：先按开始时间（有则靠前），再按 path。
        calls.sort_by(|a, b| {
            b.start_time
                .is_some()
                .cmp(&a.start_time.is_some())
                .then_with(|| a.path.cmp(&b.path))
        });
        Self { calls }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_str_round_trips_through_as_str() {
        for state in [
            CallState::Dialing,
            CallState::Alerting,
            CallState::Incoming,
            CallState::Active,
            CallState::Held,
            CallState::Waiting,
            CallState::Terminated,
            CallState::Unknown,
        ] {
            assert_eq!(
                CallState::from_clcc_state_str(state.as_str()),
                state,
                "round trip failed for {state:?}"
            );
        }
    }

    #[test]
    fn unrecognised_state_falls_back_to_unknown() {
        assert_eq!(CallState::from_clcc_state_str(""), CallState::Unknown);
        assert_eq!(CallState::from_clcc_state_str("bogus"), CallState::Unknown);
    }

    #[test]
    fn display_number_substitutes_placeholder() {
        let mut info = CallInfo::new("/call/1", "", CallState::Incoming, CallDirection::Incoming);
        assert_eq!(info.display_number(), "未知号码");
        info.phone_number = "  ".to_string();
        assert_eq!(info.display_number(), "未知号码");
        info.phone_number = "10086".to_string();
        assert_eq!(info.display_number(), "10086");
    }

    #[test]
    fn payload_sorts_connected_calls_first() {
        let mut with_start = CallInfo::new("/call/2", "1", CallState::Active, CallDirection::Outgoing);
        with_start.start_time = Some("2025-01-01T00:00:00Z".to_string());
        let without_start = CallInfo::new("/call/1", "2", CallState::Dialing, CallDirection::Outgoing);

        let payload = CallsPayload::new(vec![without_start, with_start]);
        assert_eq!(payload.calls[0].path, "/call/2");
    }
}
