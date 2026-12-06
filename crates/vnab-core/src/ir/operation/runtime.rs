//! 共享脚本 IR 中的运行时操作。

define_operations! {
    pub enum RuntimeOperation {
        NoOp => "no_op",
        SetFrameDuration => "set_frame_duration",
        MarkSeen => "mark_seen",
        StopSkip => "stop_skip",
        Wait => "wait",
        Yield => "yield",
        EngineCall => "engine_call",
        Save => "save_game",
    }
}
