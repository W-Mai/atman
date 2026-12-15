package run.atman.mobile;

import android.Manifest;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Build;
import androidx.core.app.NotificationCompat;
import androidx.core.app.NotificationManagerCompat;
import androidx.core.content.ContextCompat;
import com.google.firebase.messaging.FirebaseMessagingService;
import com.google.firebase.messaging.RemoteMessage;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.CopyOnWriteArraySet;

public class AtmanMessagingService extends FirebaseMessagingService {
    private static final String DELIVERY_CHANNEL = "atman_delivery";
    static final Set<Runnable> tokenObservers = new CopyOnWriteArraySet<>();

    @Override
    public void onNewToken(String token) {
        for (Runnable observer : tokenObservers) observer.run();
    }

    @Override
    public void onMessageReceived(RemoteMessage remoteMessage) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            return;
        }
        Map<String, String> data = remoteMessage.getData();
        String notificationId = data.get("notification_id");
        String title = remoteMessage.getNotification() != null && remoteMessage.getNotification().getTitle() != null
            ? remoteMessage.getNotification().getTitle() : "atman";
        String body = remoteMessage.getNotification() != null && remoteMessage.getNotification().getBody() != null
            ? remoteMessage.getNotification().getBody() : null;
        if (body == null) {
            String kind = data.get("kind");
            body = "approval_requested".equals(kind) ? "A tool is waiting for approval."
                : "turn_completed".equals(kind) ? "A Flow finished." : null;
        }
        if (body == null) return;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            NotificationManager manager = getSystemService(NotificationManager.class);
            if (manager != null) {
                manager.createNotificationChannel(new NotificationChannel(
                    DELIVERY_CHANNEL, "Notifications", NotificationManager.IMPORTANCE_DEFAULT));
            }
        }
        Intent intent = new Intent(this, MainActivity.class);
        intent.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        int code = 1;
        if (notificationId != null) {
            try {
                if (UUID.fromString(notificationId).version() == 4) {
                    intent.putExtra("notification_id", notificationId);
                    code = notificationId.hashCode();
                }
            } catch (IllegalArgumentException ignored) {}
        }
        PendingIntent tap = PendingIntent.getActivity(
            this, code, intent, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        NotificationCompat.Builder builder = new NotificationCompat.Builder(this, DELIVERY_CHANNEL)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(title)
            .setContentText(body)
            .setAutoCancel(true)
            .setContentIntent(tap);
        NotificationManagerCompat.from(this).notify(code, builder.build());
    }
}
