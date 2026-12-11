use crate::models::Project;

/// Deserialize a project from bytes with version header validation
///
/// # Errors
/// Returns an error if the file is invalid, version is unsupported, or deserialization fails
pub fn deserialize_project_from_bytes(bytes: &[u8]) -> Result<Project, String> {
    Project::from_bytes(bytes)
}

/// Create a download filename for a project
#[must_use]
pub fn create_export_filename(project_name: &str) -> String {
    let now = chrono::Utc::now();
    format!(
        "{}.{}.rgproject",
        project_name.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_"),
        now.format("%Y-%m-%d-%H%M%S")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_deserialize_invalid_size() {
        let bytes = vec![0u8, 1u8, 2u8];
        let result = deserialize_project_from_bytes(&bytes);
        assert!(result.is_err());
        assert!(result.expect_err("Expected error").contains("Legacy project format"));
    }

    #[test]
    fn test_deserialize_invalid_version() {
        let mut bytes = vec![0u8; 8];
        let invalid_version = 99u32;
        bytes[0..4].copy_from_slice(&invalid_version.to_le_bytes());
        let result = deserialize_project_from_bytes(&bytes);
        assert!(result.is_err());
        assert!(result.expect_err("Expected error").contains("Unsupported project version"));
    }

    #[test]
    fn test_create_export_filename() {
        let filename = create_export_filename("My Project");
        assert!(filename.starts_with("My Project."));
        assert!(filename.ends_with(".rgproject"));
    }

    #[test]
    fn test_create_export_filename_sanitizes_invalid_chars() {
        let filename = create_export_filename("My/Project\\Name:Test");
        assert!(!filename.contains('/'));
        assert!(!filename.contains('\\'));
        assert!(!filename.contains(':'));
        assert!(filename.ends_with(".rgproject"));
    }
}
