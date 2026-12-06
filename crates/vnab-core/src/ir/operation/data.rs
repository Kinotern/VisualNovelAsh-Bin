//! 共享脚本 IR 中的数据操作。

define_operations! {
    pub enum DataOperation {
        SourceLocation => "source_location",
        Record => "record",
    }
}
