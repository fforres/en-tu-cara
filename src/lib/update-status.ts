// Mirror of the Rust `updates::UpdateStatus` (src-tauri/src/updates.rs): what the
// background updater currently knows. Keep the two in sync field-for-field.
export type UpdateStatus =
  | { state: "none" }
  | { state: "downloading"; version: string }
  | { state: "ready"; version: string; notes?: string | null };
