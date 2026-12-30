package dev.pluto.browser;

import android.annotation.SuppressLint;
import android.app.Activity;
import android.app.AlertDialog;
import android.app.DownloadManager;
import android.app.role.RoleManager;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.SystemClock;
import android.text.Editable;
import android.text.TextWatcher;
import android.util.AtomicFile;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.inputmethod.InputMethodManager;
import android.webkit.CookieManager;
import android.webkit.URLUtil;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.widget.FrameLayout;
import android.widget.Toast;
import android.window.OnBackInvokedDispatcher;

import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.net.URISyntaxException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Pluto's window: the tabs, and what the bar and the panels do. {@link Bar} draws them, {@link Pages} runs the pages. */
public class MainActivity extends Activity implements Pages.Host, Bar.Actions {
    private static final int PICK_FILES = 1;
    private static final int BECOME_DEFAULT = 2;
    /** Tabs with a live page. More are put to sleep, the one unused longest first. */
    private static final int MOST_AWAKE = 6;

    private final List<Tab> tabs = new ArrayList<>();
    private Tab active;
    private FrameLayout frame;
    private FrameLayout stage;
    private Bar bar;
    private Pages pages;
    private AtomicFile session;
    /** Writes history in order, off the main thread. */
    private final ExecutorService disk = Executors.newSingleThreadExecutor();

    private View fullscreen;
    private WebChromeClient.CustomViewCallback fullscreenDone;
    private ValueCallback<Uri[]> filesChosen;
    /** A question from a page is on screen; another one has to wait for its next try. */
    private boolean asking;

    // ---------- Starting and stopping ----------

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (!Core.start(new File(getFilesDir(), "pluto").getPath())) toast("Pluto cannot save its settings on this phone.");
        session = new AtomicFile(new File(getFilesDir(), "tabs.json"));
        pages = new Pages(this);

        frame = new FrameLayout(this);
        frame.setBackgroundColor(getColor(R.color.space));
        stage = new FrameLayout(this);
        frame.addView(stage, new FrameLayout.LayoutParams(-1, -1));
        bar = new Bar(this, frame, stage, this);
        frame.setOnApplyWindowInsetsListener((view, insets) -> {
            int kinds = WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout() | WindowInsets.Type.ime();
            Insets edges = fullscreen == null ? insets.getInsets(kinds) : Insets.NONE;
            view.setPadding(edges.left, edges.top, edges.right, edges.bottom);
            return WindowInsets.CONSUMED;
        });
        setContentView(frame);
        if (Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::goBack);
        }

        restoreTabs();
        boolean again = (getIntent().getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0;
        if (state != null || again || !openFrom(getIntent())) show(active);
    }

    @Override protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        openFrom(intent);
    }

    /** A link from another app gets a tab in front. */
    private boolean openFrom(Intent intent) {
        String url = Intent.ACTION_VIEW.equals(intent.getAction()) ? intent.getDataString() : null;
        if (!Pages.isWeb(url)) return false;
        openTab(url, null, true);
        return true;
    }

    private void restoreTabs() {
        int at = 0;
        try {
            JSONObject saved = new JSONObject(new String(session.readFully(), StandardCharsets.UTF_8));
            JSONArray list = saved.getJSONArray("tabs");
            at = saved.optInt("active");
            for (int i = 0; i < list.length(); i++) {
                Tab tab = new Tab(list.getJSONObject(i).getString("url"));
                tab.title = list.getJSONObject(i).optString("title");
                if (Pages.isWeb(tab.url)) tabs.add(tab);
            }
        } catch (IOException | JSONException none) {
            // First start, or nothing usable: a new tab.
        }
        if (tabs.isEmpty()) tabs.add(new Tab(Pages.START));
        active = tabs.get(Math.max(0, Math.min(at, tabs.size() - 1)));
    }

    /** Android may end Pluto at any time once it is out of sight. */
    private void saveTabs() {
        FileOutputStream out = null;
        try {
            JSONArray list = new JSONArray();
            for (Tab tab : tabs) list.put(new JSONObject().put("url", tab.url).put("title", tab.title));
            out = session.startWrite();
            out.write(new JSONObject().put("tabs", list).put("active", tabs.indexOf(active)).toString().getBytes(StandardCharsets.UTF_8));
            session.finishWrite(out);
        } catch (IOException | JSONException error) {
            session.failWrite(out);
        }
    }

    @Override protected void onPause() {
        super.onPause();
        if (active.view != null) active.view.onPause();
        CookieManager.getInstance().flush();
        saveTabs();
    }

    @Override protected void onResume() {
        super.onResume();
        if (active.view != null) active.view.onResume();
    }

    @Override public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        if (level >= TRIM_MEMORY_BACKGROUND) for (Tab tab : tabs) if (tab != active) sleep(tab);
    }

    @Override protected void onDestroy() {
        for (Tab tab : tabs) drop(tab);
        disk.shutdown();
        super.onDestroy();
    }

    // ---------- Tabs ----------

    private Tab openTab(String url, Tab opener, boolean front) {
        Tab tab = new Tab(url);
        tab.opener = opener;
        tabs.add(opener == null ? tabs.size() : tabs.indexOf(opener) + 1, tab);
        if (front) show(tab); else bar.update();
        return tab;
    }

    private void show(Tab tab) {
        if (active != tab && active.view != null) active.view.onPause();
        stage.removeAllViews();
        active = tab;
        tab.shownAt = SystemClock.elapsedRealtime();
        if (tab.view == null) {
            pages.makeView(tab);
            Bundle saved = tab.saved;
            tab.saved = null;
            if (saved == null || tab.view.restoreState(saved) == null) load(tab, tab.url);
        }
        stage.addView(tab.view, new FrameLayout.LayoutParams(-1, -1));
        tab.view.onResume();
        bar.show();
        bar.update();
        letSomeSleep();
    }

    private void letSomeSleep() {
        while (true) {
            Tab oldest = null;
            int awake = 0;
            for (Tab tab : tabs) {
                if (tab.view == null) continue;
                awake++;
                if (tab != active && (oldest == null || tab.shownAt < oldest.shownAt)) oldest = tab;
            }
            if (awake <= MOST_AWAKE || oldest == null) return;
            sleep(oldest);
        }
    }

    private void sleep(Tab tab) {
        if (tab.view == null) return;
        Bundle saved = new Bundle();
        if (tab.view.saveState(saved) != null) tab.saved = saved;
        drop(tab);
    }

    private void drop(Tab tab) {
        if (tab.view == null) return;
        stage.removeView(tab.view);
        tab.view.destroy();
        tab.view = null;
        tab.progress = 100;
    }

    private void load(Tab tab, String url) {
        tab.failed = null;
        if (pages.dangerous(url)) phishing(tab, url);
        else tab.view.loadUrl(url);
    }

    @Override public Tab active() { return active; }
    @Override public List<Tab> tabs() { return tabs; }
    @Override public void pick(Tab tab) { show(tab); }
    @Override public void newTab() {
        openTab(Pages.START, null, true);
        bar.edit();
    }

    @Override public void close(Tab tab) {
        int at = tabs.indexOf(tab);
        if (at < 0) return;
        tabs.remove(at);
        for (Tab other : tabs) if (other.opener == tab) other.opener = null;
        drop(tab);
        if (tabs.isEmpty()) tabs.add(new Tab(Pages.START));
        if (tab != active) { bar.update(); return; }
        Tab next = tabs.contains(tab.opener) ? tab.opener : tabs.get(Math.min(at, tabs.size() - 1));
        show(next);
    }

    @Override public void go(String typed) {
        String url = Core.resolve(typed);
        if (url != null) load(active, url);
    }

    @Override public void reload() {
        if (active.progress < 100) active.view.stopLoading();
        else if (active.failed != null) load(active, active.failed);
        else active.view.reload();
    }

    @Override public void forward() { active.view.goForward(); }

    /** Up to Android 12; later ones call what onCreate registered. */
    @SuppressLint("GestureBackNavigation")
    @SuppressWarnings("deprecation")
    @Override public void onBackPressed() { goBack(); }

    private void goBack() {
        if (fullscreen != null) fullscreen(null, null);
        else if (bar.closeOpen()) return;
        else if (active.view != null && active.view.canGoBack()) active.view.goBack();
        else if (tabs.contains(active.opener)) close(active);
        else moveTaskToBack(true);
    }

    // ---------- The menu ----------

    @Override public void share() {
        Intent send = new Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, active.url);
        startActivity(Intent.createChooser(send, null));
    }

    @Override public void copyAddress() { copy(active.url); }

    private void copy(String url) {
        getSystemService(ClipboardManager.class).setPrimaryClip(ClipData.newPlainText("Address", url));
        if (Build.VERSION.SDK_INT < 33) toast("Copied");
    }

    @Override public void setDesktop(boolean on) {
        active.desktop = on;
        active.view.getSettings().setUserAgentString(Pages.userAgent(WebSettings.getDefaultUserAgent(this), on));
        active.view.reload();
    }

    @Override public void clearData() {
        new AlertDialog.Builder(this)
            .setTitle("Clear browsing data?")
            .setMessage("This removes cookies, site data, saved files and recent sites, and signs you out of websites. Open tabs stay.")
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Clear", (dialog, button) -> {
                CookieManager.getInstance().removeAllCookies(null);
                WebStorage.getInstance().deleteAllData();
                active.view.clearCache(true);
                disk.execute(Core::forgetRecents);
                toast("Cleared");
            }).show();
    }

    @Override public boolean isDefault() {
        RoleManager roles = getSystemService(RoleManager.class);
        return !roles.isRoleAvailable(RoleManager.ROLE_BROWSER) || roles.isRoleHeld(RoleManager.ROLE_BROWSER);
    }

    @SuppressWarnings("deprecation")
    @Override public void becomeDefault() {
        startActivityForResult(getSystemService(RoleManager.class).createRequestRoleIntent(RoleManager.ROLE_BROWSER), BECOME_DEFAULT);
    }

    // ---------- What pages ask for ----------

    @Override public void changed(Tab tab) { bar.update(); }
    @Override public void blockedMore(Tab tab) { if (tab == active) bar.update(); }
    @Override public void scrolled(Tab tab, int y, int by) { if (tab == active) bar.scrolled(y, by); }

    @Override public void visited(String url, String title) {
        if (Pages.isWeb(url) && !url.equals(Pages.START) && !disk.isShutdown()) disk.execute(() -> Core.remember(url, title));
    }

    /** Shows a question unless one is open already. */
    private boolean ask(AlertDialog.Builder question) {
        if (asking || isFinishing()) return false;
        asking = true;
        question.setOnDismissListener(dialog -> asking = false).show();
        return true;
    }

    @Override public void phishing(Tab tab, String url) {
        String site = Core.siteHost(url);
        Runnable leave = () -> {
            if (tab.view == null || (tab.view.getUrl() != null && !url.equals(tab.view.getUrl()))) return;
            if (tab.view.canGoBack()) tab.view.goBack(); else tab.view.loadUrl(Pages.START);
        };
        boolean asked = ask(new AlertDialog.Builder(this)
            .setTitle("This site may be malicious")
            .setMessage(site + " is on the list of known phishing sites.\n\nVisit it anyway?")
            .setPositiveButton("Go back", (dialog, button) -> leave.run())
            .setOnCancelListener(dialog -> leave.run())
            .setNegativeButton("Visit anyway", (dialog, button) -> {
                pages.trusted.add(site);
                if (tab.view != null) tab.view.loadUrl(url);
            }));
        if (!asked) leave.run();
    }

    /** tel:, mailto:, intent: and the like. Such a link only gets to name an app, not a part of one. */
    @Override public void openElsewhere(Tab tab, String url) {
        Intent intent;
        try {
            intent = url.regionMatches(true, 0, "intent:", 0, 7) ? Intent.parseUri(url, Intent.URI_INTENT_SCHEME) : new Intent(Intent.ACTION_VIEW, Uri.parse(url));
        } catch (URISyntaxException wrong) {
            return;
        }
        String scheme = String.valueOf(intent.getScheme());
        if (scheme.equalsIgnoreCase("file") || scheme.equalsIgnoreCase("content")) return;
        intent.addCategory(Intent.CATEGORY_BROWSABLE);
        intent.setComponent(null);
        intent.setSelector(null);
        intent.setClipData(null);
        intent.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        String instead = intent.getStringExtra("browser_fallback_url");
        String site = Core.siteHost(tab.url);
        ask(new AlertDialog.Builder(this)
            .setTitle("Open another app?")
            .setMessage((site == null ? "This page" : site) + " wants to open a link in another app.")
            .setNegativeButton("Stay here", null)
            .setPositiveButton("Open", (dialog, button) -> {
                try {
                    startActivity(intent);
                } catch (ActivityNotFoundException | SecurityException none) {
                    if (Pages.isWeb(instead) && tab.view != null) load(tab, instead);
                    else toast("No app on this phone can open that link.");
                }
            }));
    }

    @Override public Tab openWindow(Tab opener) {
        Tab tab = new Tab("about:blank");
        tab.opener = opener;
        tabs.add(tabs.indexOf(opener) + 1, tab);
        // The page that asked fills it, so there is nothing to load.
        pages.makeView(tab);
        show(tab);
        return tab;
    }

    @Override public void closeWindow(Tab tab) { if (tab.opener != null) close(tab); }

    /** Android ended the page's process: to get memory back, or because the page broke it. */
    @Override public void crashed(Tab tab, boolean itsFault) {
        drop(tab);
        tab.saved = null;
        if (tab != active) return;
        long now = SystemClock.elapsedRealtime();
        if (itsFault && tab.crashedAt != 0 && now - tab.crashedAt < 30_000) {
            toast("That page keeps crashing.");
            tab.url = Pages.START;
        }
        if (itsFault) tab.crashedAt = now;
        show(tab);
    }

    @Override public void download(Tab tab, String url, String userAgent, String disposition, String mime) {
        // A tab that was only opened for the file has nothing to show.
        if (tab.view != null && tab.view.getUrl() == null && tab.opener != null) close(tab);
        if (!Pages.isWeb(url)) { toast("Pluto for Android cannot save this kind of file yet."); return; }
        String name = URLUtil.guessFileName(url, disposition, mime);
        ask(new AlertDialog.Builder(this)
            .setTitle("Download this file?")
            .setMessage(name + "\nfrom " + Uri.parse(url).getHost())
            .setNegativeButton("Cancel", null)
            .setPositiveButton("Download", (dialog, button) -> {
                DownloadManager.Request request = new DownloadManager.Request(Uri.parse(url))
                    .setTitle(name)
                    .setMimeType(mime)
                    .addRequestHeader("User-Agent", userAgent)
                    .setNotificationVisibility(DownloadManager.Request.VISIBILITY_VISIBLE_NOTIFY_COMPLETED)
                    .setDestinationInExternalPublicDir(Environment.DIRECTORY_DOWNLOADS, name);
                String cookies = CookieManager.getInstance().getCookie(url);
                if (cookies != null) request.addRequestHeader("Cookie", cookies);
                try {
                    getSystemService(DownloadManager.class).enqueue(request);
                    toast("Downloading " + name);
                } catch (RuntimeException error) {
                    toast("The download could not start.");
                }
            }));
    }

    @Override public void heldDown(Tab tab, String link) {
        ask(new AlertDialog.Builder(this)
            .setTitle(Uri.parse(link).getHost())
            .setItems(new String[] {"Open in a new tab", "Copy address"}, (dialog, item) -> {
                if (item == 0) { openTab(link, tab, false); toast("Opened in a new tab"); }
                else copy(link);
            }));
    }

    @Override public void fullscreen(View view, WebChromeClient.CustomViewCallback done) {
        if (fullscreen != null) {
            frame.removeView(fullscreen);
            WebChromeClient.CustomViewCallback finished = fullscreenDone;
            fullscreen = null;
            fullscreenDone = null;
            finished.onCustomViewHidden();
        }
        fullscreen = view;
        fullscreenDone = done;
        WindowInsetsController system = frame.getWindowInsetsController();
        if (view != null) {
            view.setBackgroundColor(0xff000000);
            frame.addView(view, new FrameLayout.LayoutParams(-1, -1));
        }
        if (system != null) {
            system.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            if (view != null) system.hide(WindowInsets.Type.systemBars()); else system.show(WindowInsets.Type.systemBars());
        }
        frame.requestApplyInsets();
    }

    @SuppressWarnings("deprecation")
    @Override public boolean pickFiles(ValueCallback<Uri[]> chosen, WebChromeClient.FileChooserParams wanted) {
        if (filesChosen != null) filesChosen.onReceiveValue(null);
        filesChosen = chosen;
        Intent pick = wanted.createIntent();
        if (wanted.getMode() == WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE) pick.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
        try {
            startActivityForResult(pick, PICK_FILES);
            return true;
        } catch (ActivityNotFoundException none) {
            filesChosen = null;
            return false;
        }
    }

    @Override protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request == BECOME_DEFAULT) { bar.update(); return; }
        if (request != PICK_FILES || filesChosen == null) return;
        Uri[] files = WebChromeClient.FileChooserParams.parseResult(result, data);
        ClipData several = result == RESULT_OK && data != null ? data.getClipData() : null;
        if (several != null) {
            files = new Uri[several.getItemCount()];
            for (int i = 0; i < files.length; i++) files[i] = several.getItemAt(i).getUri();
        }
        filesChosen.onReceiveValue(files);
        filesChosen = null;
    }

    // ---------- Small things ----------

    void toast(String text) { Toast.makeText(this, text, Toast.LENGTH_SHORT).show(); }

    void keyboard(View field, boolean open) {
        InputMethodManager keyboard = getSystemService(InputMethodManager.class);
        if (open) keyboard.showSoftInput(field, 0); else keyboard.hideSoftInputFromWindow(field.getWindowToken(), 0);
    }

    /** A {@link TextWatcher} for the one moment that matters. */
    static TextWatcher typed(Runnable then) {
        return new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) { }
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) { }
            @Override public void afterTextChanged(Editable s) { then.run(); }
        };
    }
}
