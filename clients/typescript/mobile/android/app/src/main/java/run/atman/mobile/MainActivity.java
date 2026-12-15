package run.atman.mobile;

import android.os.Bundle;
import android.webkit.WebView;
import androidx.activity.OnBackPressedCallback;
import androidx.core.splashscreen.SplashScreen;
import com.getcapacitor.BridgeActivity;

public class MainActivity extends BridgeActivity {
    @Override
    public void onCreate(Bundle state) {
        SplashScreen.installSplashScreen(this);
        registerPlugin(AtmanDevicePlugin.class);
        super.onCreate(state);
        getOnBackPressedDispatcher().addCallback(this, new OnBackPressedCallback(true) {
            @Override
            public void handleOnBackPressed() {
                WebView webView = getBridge() == null ? null : getBridge().getWebView();
                if (webView == null) {
                    moveTaskToBack(true);
                    return;
                }
                String script = "(function(){" +
                    "var d=document.querySelector('dialog[open]');" +
                    "if(d){var c=d.querySelector('button[aria-label*=\"Close\" i],button[aria-label*=\"Cancel\" i],button.close');if(c){c.click();return 'consumed';}if(d.hasAttribute('open')){d.close();return 'consumed';}}" +
                    "if(document.querySelector('.shell.sidebar-open')){var s=document.querySelector('.projects-scrim');if(s){s.click();return 'consumed';}}" +
                    "if(document.querySelector('.shell.overview-open')){var b=document.querySelector('.focus-back');if(b&&!b.hidden){b.click();return 'consumed';}}" +
                    "var m=document.querySelector('#flow-map-workspace:not([hidden])');if(m){var t=document.querySelector('.map-toggle');if(t){t.click();return 'consumed';}}" +
                    "return 'pass';" +
                    "})()";
                webView.evaluateJavascript(script, result -> {
                    if (result != null && result.contains("consumed")) return;
                    moveTaskToBack(true);
                });
            }
        });
    }
}
