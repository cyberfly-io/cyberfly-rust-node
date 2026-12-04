# Mobile Edge Acceptance Report

**Repository:** `mobile-node`  
**Scope:** Opt-in Android LiteRT-LM integration & hardware safety gating

## 1. Implemented Changes

- `mobile-node/rust/src/inference.rs`: Added `MobileAiPolicy`, `EdgeTelemetrySnapshot`, `EdgeModelProfile` (`gemma-4-E2B-it-litert-lm`, `embeddinggemma-2-text-270m`), `evaluate_edge_readiness()`, `allow_model_download()`, and `build_edge_advertisement()` with unit tests verifying default-off opt-in, thermal throttling, charger requirement, RAM floor checks, and engine health gating.
- Preserved binary postcard compatibility for `DiscoveryNode` on `cyberfly-discovery-v2-postcard!!` by keeping edge AI capability metadata decoupled.
- `mobile-node/android/app/src/main/kotlin/io/cyberfly/cyberfly_mobile_node/MainActivity.kt`: Added MethodChannel `io.cyberfly.mobile/edge_ai` reading live `BatteryManager`, `PowerManager` thermal status (API 29+), unmetered Wi-Fi status, `ActivityManager.MemoryInfo` free RAM, and reflective `com.google.ai.edge.litertlm.Engine` link presence.
- `mobile-node/lib/services/edge_ai_service.dart` & `mobile-node/lib/screens/settings_screen.dart`: Added persisted opt-in **Edge AI Inference (Opt-In)** toggles (`Enable Edge AI Worker`, `Require Charger`, `Wi-Fi Only Model Downloads`) and live telemetry display.

## 2. Device Hardware Acceptance (Pending Hardware)

- Bundling the upstream LiteRT-LM Android AAR dependency, Flutter Android APK build, and physical Android smartphone thermal/battery inference acceptance remain pending Android SDK/device test execution.
