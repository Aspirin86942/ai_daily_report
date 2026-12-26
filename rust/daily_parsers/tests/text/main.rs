use daily_parsers::settings::TextParseProfile;

mod boundaries;
mod csv_reference;
mod json_reference;
mod markdown_budget;
mod tables;

// 这里显式允许 GB18030。仅验证默认编码的 CSV 及不对称窗口的分配测试保持自己的配置。
fn gb18030_profile(bytes: usize, chars: usize) -> TextParseProfile {
    TextParseProfile {
        csv_encodings: vec!["utf-8".into(), "utf-8-sig".into(), "gb18030".into()],
        backend: "light_text_v2".into(),
        read_head_bytes: bytes as u64,
        read_tail_bytes: bytes as u64,
        max_chars: chars as u64,
        excerpt_max_chars: chars as u64,
    }
}
