use super::*;

#[test]
fn model_files_require_both_size_and_hash() {
    let dir = tempfile::tempdir().unwrap();
    let model = dir.path().join("model.mnn");
    let expected = reader_sha256(b"known".as_slice()).unwrap();
    assert!(matches!(
        verified_model(&model, 5, &expected),
        Err(PdfError::OcrModelMissing)
    ));
    std::fs::write(&model, b"shorter").unwrap();
    assert!(matches!(
        verified_model(&model, 5, &expected),
        Err(PdfError::OcrModelMismatch)
    ));
    std::fs::write(&model, b"other").unwrap();
    assert!(matches!(
        verified_model(&model, 5, &expected),
        Err(PdfError::OcrModelMismatch)
    ));
    std::fs::write(&model, b"known").unwrap();
    assert!(verified_model(&model, 5, &expected).is_ok());
}
