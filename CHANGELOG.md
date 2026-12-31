# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added
- Core schema type system with JSON deserialization
- Schema parser and validator
- Dynamic option resolution (static, script, function, file_list)
- Option caching system with TTL
- Config store with nested field access
- TOML config loader with environment variable expansion
- Config saver with schema-driven comment generation
- Widget system:
  - TextInput with cursor navigation
  - Toggle for boolean values
  - Dropdown for enum selection
  - SearchableDropdown with fuzzy filtering
  - NumberInput with validation
- Theme system respecting terminal colors
- Comprehensive test coverage (schema parsing, config loading, widgets)
- Public API with builder pattern
- Environment variable expansion (~, $VAR, ${VAR})

### Fixed
- An edit is saved when it is confirmed with Enter. Before, every key was saved and Esc kept the half-typed value
- A save changes only the edited setting. Tables, lists, comments, and keys and sections outside the schema stay in the file
- A field whose value does not fit its type no longer opens for editing, so the value cannot be erased
- A table with a dotted key no longer causes a panic
- The terminal is restored after an error and after a panic on the thread that runs the screen. On Unix it is also restored after a panic elsewhere that ends the process, a process exit, an abort, SIGHUP, SIGINT and SIGTERM. A panic on another thread that the process survives leaves the screen running, and so does the end of a forked child

### Changed
- `ConfigStore::set_nested` returns an error when a parent of the path is not a table
- A save no longer adds settings that are missing from the file with their default values
- Widgets use Color::Reset by default to respect user's terminal theme

## [0.1.0] - Initial Release

Built by Mason Rhodes
