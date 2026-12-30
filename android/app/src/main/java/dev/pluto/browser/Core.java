package dev.pluto.browser;

/** The Rust code shared with Pluto for Windows and Linux; see core/src/bridge.rs. Safe to call from any thread. */
final class Core {
    static { System.loadLibrary("pluto"); }
    private Core() { }

    /** Call first. False if the data folder cannot be used; Magic Guard and settings are then off. */
    static native boolean start(String dir);

    /** The address to load for typed text, always http(s); null if it is blank. */
    static native String resolve(String typed);
    static native String startPage();
    /** The host of an http(s) address, or null. */
    static native String siteHost(String url);

    static native boolean isPhishing(String url);
    /** Whether Magic Guard stops this request. Never ask about a tab's own document. */
    static native boolean blocks(String url, String page, String dest, String mode, String accept, String referrer);
    static native boolean guardWorks();
    static native boolean guardOn();
    static native void setGuardOn(boolean on);
    static native boolean siteProtected(String page);
    static native void setSiteProtected(String page, boolean on);

    static native boolean alwaysShowBar();
    static native void setAlwaysShowBar(boolean on);

    static native void remember(String url, String title);
    static native void forgetRecents();
    /** Up to six recent sites as [{"url", "title"}]. */
    static native String suggestions(String typed);
}
