package dev.pluto.browser;

import android.annotation.SuppressLint;
import android.graphics.Bitmap;
import android.net.Uri;
import android.net.http.SslError;
import android.os.Message;
import android.text.TextUtils;
import android.view.View;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.ServiceWorkerClient;
import android.webkit.ServiceWorkerController;
import android.webkit.SslErrorHandler;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.io.ByteArrayInputStream;
import java.nio.charset.StandardCharsets;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.regex.Matcher;
import java.util.regex.Pattern;

/** Makes the WebViews and answers their questions: Magic Guard, phishing, new windows, errors. */
final class Pages {
    // `.invalid` is reserved (RFC 2606): it can never resolve to a real site.
    static final String START = "https://start.pluto.invalid/";

    /** What the window does when something happens in a page. Always called on the main thread. */
    interface Host {
        void changed(Tab tab);
        void blockedMore(Tab tab);
        void scrolled(Tab tab, int y, int by);
        void phishing(Tab tab, String url);
        void openElsewhere(Tab tab, String url);
        /** A new tab in front, with its view made and nothing loaded. */
        Tab openWindow(Tab opener);
        void closeWindow(Tab tab);
        void crashed(Tab tab, boolean itsFault);
        void download(Tab tab, String url, String userAgent, String disposition, String mime);
        void heldDown(Tab tab, String link);
        void fullscreen(View view, WebChromeClient.CustomViewCallback done);
        boolean pickFiles(ValueCallback<Uri[]> chosen, WebChromeClient.FileChooserParams wanted);
        void visited(String url, String title);
    }

    private final MainActivity activity;
    private final Host host;
    /** Phishing hosts the user chose to visit anyway, until Pluto is closed. */
    final Set<String> trusted = ConcurrentHashMap.newKeySet();

    Pages(MainActivity activity) {
        this.activity = activity;
        this.host = activity;
        ServiceWorkerController.getInstance().setServiceWorkerClient(new ServiceWorkerClient() {
            @Override public WebResourceResponse shouldInterceptRequest(WebResourceRequest request) {
                return blocks(request, "") ? refused() : null;
            }
        });
    }

    @SuppressLint("SetJavaScriptEnabled")
    void makeView(Tab tab) {
        WebView view = new WebView(activity);
        WebSettings settings = view.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setSupportMultipleWindows(true);
        settings.setUseWideViewPort(true);
        settings.setLoadWithOverviewMode(true);
        settings.setBuiltInZoomControls(true);
        settings.setDisplayZoomControls(false);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_COMPATIBILITY_MODE);
        settings.setUserAgentString(userAgent(WebSettings.getDefaultUserAgent(activity), tab.desktop));
        view.setWebViewClient(new Client(tab));
        view.setWebChromeClient(new Chrome(tab));
        view.setDownloadListener((url, agent, disposition, mime, length) -> {
            // The page stays: requests are its again, not the file's.
            tab.page = view.getUrl() == null ? "" : view.getUrl();
            host.download(tab, url, agent, disposition, mime);
        });
        view.setOnScrollChangeListener((v, x, y, oldX, oldY) -> host.scrolled(tab, y, y - oldY));
        view.setOnLongClickListener(v -> {
            WebView.HitTestResult hit = view.getHitTestResult();
            if (hit.getType() != WebView.HitTestResult.SRC_ANCHOR_TYPE && hit.getType() != WebView.HitTestResult.SRC_IMAGE_ANCHOR_TYPE) return false;
            Message found = new android.os.Handler(activity.getMainLooper(), message -> {
                String link = message.getData().getString("url");
                if (isWeb(link)) host.heldDown(tab, link);
                return true;
            }).obtainMessage();
            view.requestFocusNodeHref(found);
            return true;
        });
        tab.view = view;
    }

    /**
     * Pluto is a browser, not an app with a page in it: without WebView's own marks sites treat it as one. The
     * desktop version is what the same engine sends on Linux.
     */
    static String userAgent(String own, boolean desktop) {
        Matcher engine = Pattern.compile("Chrome/(\\d+)").matcher(own);
        if (desktop && engine.find()) {
            return "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/" + engine.group(1) + ".0.0.0 Safari/537.36";
        }
        return own.replace("; wv)", ")").replaceFirst(" Version/[\\d.]+", "");
    }

    static boolean isWeb(String url) {
        return url != null && (url.regionMatches(true, 0, "https://", 0, 8) || url.regionMatches(true, 0, "http://", 0, 7));
    }

    /** True if the page may not be opened, because it is a known phishing site nobody chose to visit. */
    boolean dangerous(String url) {
        return Core.isPhishing(url) && !trusted.contains(String.valueOf(Core.siteHost(url)));
    }

    private static String header(Map<String, String> headers, String name) {
        for (Map.Entry<String, String> entry : headers.entrySet()) {
            if (name.equalsIgnoreCase(entry.getKey())) return entry.getValue();
        }
        return "";
    }

    private static boolean blocks(WebResourceRequest request, String page) {
        Map<String, String> headers = request.getRequestHeaders();
        return Core.blocks(request.getUrl().toString(), page, header(headers, "Sec-Fetch-Dest"), header(headers, "Sec-Fetch-Mode"),
            header(headers, "Accept"), header(headers, "Referer"));
    }

    /** What a blocked request gets, as on Windows: an empty 403. */
    private static WebResourceResponse refused() {
        return new WebResourceResponse("text/plain", "utf-8", 403, "Blocked", Map.of(), new ByteArrayInputStream(new byte[0]));
    }

    private static WebResourceResponse html(String page) {
        return new WebResourceResponse("text/html", "utf-8", new ByteArrayInputStream(page.getBytes(StandardCharsets.UTF_8)));
    }

    private final class Client extends WebViewClient {
        private final Tab tab;
        Client(Tab tab) { this.tab = tab; }

        /** Called on a network thread. */
        @Override public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
            if (!request.isForMainFrame()) {
                if (!blocks(request, tab.page)) return null;
                tab.blocked.incrementAndGet();
                view.post(() -> host.blockedMore(tab));
                return refused();
            }
            String url = request.getUrl().toString();
            tab.page = url;
            tab.blocked.set(0);
            if (url.equals(START)) return html(String.valueOf(Core.startPage()));
            // Links and typed addresses were checked before; this catches forms and restored tabs.
            if (dangerous(url)) {
                view.post(() -> host.phishing(tab, url));
                return html("");
            }
            return null;
        }

        @Override public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
            String url = request.getUrl().toString();
            if (isWeb(url)) {
                if (!request.isForMainFrame() || !dangerous(url)) return false;
                host.phishing(tab, url);
                return true;
            }
            String scheme = String.valueOf(request.getUrl().getScheme()).toLowerCase(java.util.Locale.ROOT);
            switch (scheme) {
                case "about": case "blob": case "data": return false;
                case "file": case "content": case "javascript": return true;
                default:
                    if (request.isForMainFrame() || request.hasGesture()) host.openElsewhere(tab, url);
                    return true;
            }
        }

        @Override public void onPageStarted(WebView view, String url, Bitmap icon) {
            if (!url.equals(tab.url)) tab.title = "";
            tab.url = url;
            tab.page = url;
            tab.progress = 0;
            if (!url.equals(tab.failed)) tab.failed = null;
            host.changed(tab);
        }

        @Override public void doUpdateVisitedHistory(WebView view, String url, boolean isReload) {
            tab.url = url;
            tab.page = url;
            if (tab.failed == null) host.visited(url, "");
            host.changed(tab);
        }

        @Override public void onPageFinished(WebView view, String url) {
            tab.progress = 100;
            host.changed(tab);
        }

        /** Never offers a way past: on the open web a wrong certificate may be someone listening in. */
        @Override public void onReceivedSslError(WebView view, SslErrorHandler handler, SslError error) {
            handler.cancel();
            String url = error.getUrl();
            if (!url.equals(tab.page)) return; // Only a part of the page.
            tab.failed = url;
            String site = TextUtils.htmlEncode(String.valueOf(Uri.parse(url).getHost()));
            view.loadDataWithBaseURL(url, "<!doctype html><meta name=viewport content='width=device-width'><title>Not secure</title>"
                + "<body style='background:#020204;color:#f1f4ff;font:16px/1.5 sans-serif;padding:20vh 24px'><h2>This connection is not secure</h2>"
                + "<p>" + site + " could not prove that it is the real site, so Pluto did not open it. "
                + "If this happens everywhere, check the date on your phone.</p>", "text/html", "utf-8", url);
        }

        @Override public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
            host.crashed(tab, detail.didCrash());
            return true;
        }
    }

    private final class Chrome extends WebChromeClient {
        private final Tab tab;
        Chrome(Tab tab) { this.tab = tab; }

        @Override public void onProgressChanged(WebView view, int progress) {
            tab.progress = progress;
            host.changed(tab);
        }

        @Override public void onReceivedTitle(WebView view, String title) {
            tab.title = title == null ? "" : title;
            if (tab.failed == null) host.visited(tab.url, tab.title);
            host.changed(tab);
        }

        /** Only for a tap: pages that open windows on their own mean advertisements. */
        @Override public boolean onCreateWindow(WebView view, boolean isDialog, boolean tapped, Message result) {
            if (!tapped) return false;
            Tab opened = host.openWindow(tab);
            ((WebView.WebViewTransport) result.obj).setWebView(opened.view);
            result.sendToTarget();
            return true;
        }

        @Override public void onCloseWindow(WebView view) { host.closeWindow(tab); }

        @Override public void onShowCustomView(View view, CustomViewCallback callback) { host.fullscreen(view, callback); }
        @Override public void onHideCustomView() { host.fullscreen(null, null); }

        @Override public boolean onShowFileChooser(WebView view, ValueCallback<Uri[]> chosen, FileChooserParams wanted) {
            return host.pickFiles(chosen, wanted);
        }
        // Camera, microphone and location are refused by default, as on Linux.
    }
}
