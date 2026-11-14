//! "Is this the customer's own code?" heuristics. Used for grouping and for deciding whether a
//! result counts as fully symbolicated.

/// JS/TS source paths (after mapping) or generated files (before mapping).
pub fn js(file: Option<&str>, collector_hint: Option<bool>) -> bool {
    let Some(file) = file else { return collector_hint.unwrap_or(false) };
    let f = file;
    if f.contains("node_modules/")
        || f.starts_with("node:")
        || f.starts_with("internal/")
        || f == "native"
        || f.contains("[native code]")
        || f.contains("webpack/runtime")
        // Turbopack's own runtime: `[turbopack]/browser/runtime/base/runtime-base.ts`
        || f.starts_with("[turbopack]/")
        || f.contains("turbopack:///[turbopack]/")
        || f.contains("(webpack)")
        || f.contains("/next/dist/")
        || f.contains("webpack-internal:///(")
        || f.contains("InternalBytecode")
        // bundler-internal modules: `?2004`, `external commonjs "next/dist/…"`
        || f.starts_with('?')
        || f.starts_with("external ")
    {
        return false;
    }
    collector_hint.unwrap_or(true)
}

const JAVA_SYSTEM_PREFIXES: &[&str] = &[
    "java.",
    "javax.",
    "jdk.",
    "sun.",
    "kotlin.",
    "kotlinx.",
    "android.",
    "androidx.",
    "dalvik.",
    "com.android.",
    "com.google.android.",
    "libcore.",
    "com.facebook.react.",
    "com.facebook.jni.",
    "com.facebook.hermes.",
    "expo.modules.kotlin.",
    "expo.modules.core.",
    "okhttp3.",
    "okio.",
];

pub fn java(class: Option<&str>) -> bool {
    match class {
        Some(c) => !JAVA_SYSTEM_PREFIXES.iter().any(|p| c.starts_with(p)),
        None => false,
    }
}

/// Native image: only the main executable is in-app. Bundled frameworks (Hermes, React, Swift
/// runtime) are shipped with the app but are not the customer's code.
pub fn native_image(image_name: Option<&str>, main_image: Option<&str>) -> bool {
    let Some(name) = image_name else { return false };
    match main_image {
        Some(main) => name.rsplit('/').next().unwrap_or(name) == main,
        // Android tombstones name no main executable: libraries shipped inside the APK live
        // under the app's install dir, everything else is the platform.
        None => name.starts_with("/data/app/") || name.starts_with("/data/data/"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_paths() {
        assert!(js(Some("src/offer/submit.ts"), None));
        assert!(!js(Some("node_modules/react/index.js"), None));
        assert!(!js(Some("../../node_modules/@trpc/client/dist/index.mjs"), Some(true)));
        assert!(!js(Some("node:internal/process/task_queues"), None));
        assert!(!js(None, None));
        // Turbopack names its runtime `[turbopack]/…` and the app `[project]/…` (G8 matrix).
        assert!(!js(Some("[turbopack]/browser/runtime/base/runtime-base.ts"), Some(true)));
        assert!(!js(Some("turbopack:///[turbopack]/shared/runtime-utils.ts"), None));
        assert!(js(Some("examples/next-matrix/app/(app)/chunk/page.tsx"), None));
    }

    #[test]
    fn java_classes() {
        assert!(java(Some("com.saatinekadar.offer.OfferRepository")));
        assert!(!java(Some("kotlinx.coroutines.DispatchedTask")));
        assert!(!java(Some("android.os.Looper")));
    }

    #[test]
    fn native() {
        assert!(native_image(Some("/var/containers/Bundle/Application/X/MyApp.app/MyApp"), Some("MyApp")));
        assert!(!native_image(Some("/var/containers/Bundle/Application/X/MyApp.app/Frameworks/hermes.framework/hermes"), Some("MyApp")));
        assert!(!native_image(Some("/usr/lib/system/libsystem_kernel.dylib"), Some("MyApp")));
        assert!(native_image(Some("/data/app/~~x/com.example-1/lib/arm64/libexample.so"), None));
        assert!(!native_image(Some("/apex/com.android.art/lib64/libart.so"), None));
    }
}
