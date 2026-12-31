//! Image capture helpers re-exported from Driver Kit, plus Testrun schema alignment tests.
pub use canonic_driver_kit_media::capture::*;

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, ImageFormat};
    use serde_json::json;
    use std::io::Cursor;

    #[test]
    fn registered_capture_bounds_match_the_image_transformer() {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgb8(4, 4)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        let source = bytes.into_inner();
        let definition = crate::catalog::definition("screenshot").unwrap();
        let schema = &definition["inputSchema"];
        for scale in [-1.0, 0.0, 0.25, 1.0, 1.1] {
            let input = json!({"runId":"run","goalId":"goal","sessionId":"session","scale":scale});
            assert_eq!(
                crate::schema::validate(schema, &input).is_ok(),
                transform(&source, "png", scale, None).is_ok(),
                "scale {scale}"
            );
        }
        for (width, height) in [(0.0, 1.0), (1.0, 0.0), (0.5, 0.5), (1.0, 1.0)] {
            let region = json!({"x":0,"y":0,"width":width,"height":height});
            let input =
                json!({"runId":"run","goalId":"goal","sessionId":"session","region":region});
            let crop: Region = serde_json::from_value(region).unwrap();
            assert_eq!(
                crate::schema::validate(schema, &input).is_ok(),
                transform(&source, "png", 1.0, Some(&crop)).is_ok(),
                "crop {width}x{height}"
            );
        }
    }
}
