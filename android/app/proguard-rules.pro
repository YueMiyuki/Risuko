-keep class app.risuko.mobile.bridge.RisukoBridge { *; }
-keep class app.risuko.mobile.MainActivity {
    public static ** stageContentUri(java.lang.String);
    public static ** pickDirectory(java.lang.String);
    public static ** requestAllFilesAccess();
    public static ** setSystemBars(boolean);
    public static ** showDownloadNotification(int, int, java.lang.String);
    public static ** hideDownloadNotification();
    public static ** openFile(java.lang.String, java.lang.String);
    public static ** revealFolder(java.lang.String);
    native <methods>;
}
-keep,includedescriptorclasses class org.rustls.platformverifier.** { *; }
