-keep class app.risuko.mobile.bridge.RisukoBridge { *; }
-keep class app.risuko.mobile.MainActivity {
    public static ** stageContentUri(java.lang.String);
}
-keep,includedescriptorclasses class org.rustls.platformverifier.** { *; }
