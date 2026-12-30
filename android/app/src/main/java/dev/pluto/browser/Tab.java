package dev.pluto.browser;

import android.os.Bundle;
import android.webkit.WebView;

import java.util.concurrent.atomic.AtomicInteger;

/** One tab. Without a {@link #view} it is asleep and loads again when shown. */
final class Tab {
    /** What the address shows: the page that is really there. */
    String url;
    String title = "";
    WebView view;
    /** Back history and scroll position from before it went to sleep. */
    Bundle saved;
    /** The tab whose link opened this one; Back returns there. */
    Tab opener;
    boolean desktop;
    int progress = 100;
    /** The address that could not be loaded safely, while a message about it is showing. */
    String failed;
    long shownAt;
    long crashedAt;

    /** The page whose requests are being judged. Read on WebView's network threads. */
    volatile String page = "";
    final AtomicInteger blocked = new AtomicInteger();

    Tab(String url) { this.url = url; }
}
