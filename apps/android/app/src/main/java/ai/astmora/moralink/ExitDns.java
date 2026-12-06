package ai.astmora.moralink;

import android.os.Build;
import android.util.Log;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.util.Collections;
import java.util.Locale;

import javax.net.ssl.SNIHostName;
import javax.net.ssl.SSLParameters;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;

/**
 * DNS-over-HTTPS fallback to AliDNS when direct UDP/53 to domestic resolvers
 * is blocked on a restricted Wi-Fi or cellular network. Because `ai.astmora.moralink`
 * is excluded via `VpnService.Builder.addDisallowedApplication()`, sockets created
 * here always traverse the physical underlay directly. Native `exit_dns` validates
 * every returned A record against `ExitBypassPolicy` (geoip:cn + user excludes)
 * and forwards any foreign or poisoned answer through the exit node instead.
 */
public final class ExitDns {
    private static final String TAG = "AstmoraVpn";
    private static final String HOST = "dns.alidns.com";
    private static final byte[][] SERVERS = {
            {(byte) 223, 5, 5, 5},
            {(byte) 223, 6, 6, 6},
    };
    private static final int PORT = 443;
    private static final int TIMEOUT_MS = 2500;
    private static final int MAX_MESSAGE = 4096;
    private static final int MAX_HTTP = 8192;
    private static volatile boolean loggedSuccess;

    private ExitDns() {}

    /** Returns a DNS wire response, or null when both resolvers fail. */
    public static byte[] exchange(byte[] query) {
        if (query == null || query.length < 12 || query.length > MAX_MESSAGE) {
            return null;
        }
        for (byte[] server : SERVERS) {
            try {
                byte[] body = post(server, query);
                byte[] accepted = accept(query, body);
                if (accepted != null) {
                    if (!loggedSuccess) {
                        loggedSuccess = true;
                        Log.i(TAG, "exit split-dns answered via AliDNS DoH fallback");
                    }
                    return accepted;
                }
            } catch (Exception error) {
                Log.w(TAG, "exit split-dns DoH " + format(server) + " failed: "
                        + error.getClass().getSimpleName() + ": " + error.getMessage());
            }
        }
        return null;
    }

    static byte[] accept(byte[] query, byte[] body) {
        if (query == null || body == null || query.length < 12 || body.length < 12 || body.length > MAX_MESSAGE) {
            return null;
        }
        if (body[0] != query[0] || body[1] != query[1] || (body[2] & 0x80) == 0) {
            return null;
        }
        return body;
    }

    private static byte[] post(byte[] ip, byte[] query) throws Exception {
        InetAddress address = InetAddress.getByAddress(HOST, ip);
        SSLSocketFactory factory = (SSLSocketFactory) SSLSocketFactory.getDefault();
        SSLSocket socket = (SSLSocket) factory.createSocket();
        socket.setSoTimeout(TIMEOUT_MS);
        try {
            socket.connect(new InetSocketAddress(address, PORT), TIMEOUT_MS);
            SSLParameters parameters = socket.getSSLParameters();
            parameters.setServerNames(Collections.singletonList(new SNIHostName(HOST)));
            parameters.setEndpointIdentificationAlgorithm("HTTPS");
            if (Build.VERSION.SDK_INT >= 29) {
                parameters.setApplicationProtocols(new String[]{"http/1.1"});
            }
            socket.setSSLParameters(parameters);
            socket.startHandshake();
            OutputStream out = socket.getOutputStream();
            out.write(request(query));
            out.flush();
            return readBody(socket.getInputStream());
        } finally {
            socket.close();
        }
    }

    private static byte[] request(byte[] query) {
        String head = "POST /dns-query HTTP/1.1\r\n"
                + "Host: " + HOST + "\r\n"
                + "Content-Type: application/dns-message\r\n"
                + "Accept: application/dns-message\r\n"
                + "Content-Length: " + query.length + "\r\n"
                + "Connection: close\r\n\r\n";
        byte[] header = head.getBytes(StandardCharsets.US_ASCII);
        byte[] all = new byte[header.length + query.length];
        System.arraycopy(header, 0, all, 0, header.length);
        System.arraycopy(query, 0, all, header.length, query.length);
        return all;
    }

    private static byte[] readBody(InputStream in) throws Exception {
        ByteArrayOutputStream raw = new ByteArrayOutputStream();
        byte[] buf = new byte[2048];
        while (raw.size() <= MAX_HTTP) {
            HttpParse parsed = parseHttp(raw.toByteArray());
            if (parsed.complete) {
                return parsed.body;
            }
            int n = in.read(buf);
            if (n < 0) {
                HttpParse last = parseHttp(raw.toByteArray());
                return last.complete ? last.body : null;
            }
            if (n == 0) {
                return null;
            }
            raw.write(buf, 0, n);
        }
        return null;
    }

    static HttpParse parseHttp(byte[] raw) {
        int headerEnd = indexOf(raw, "\r\n\r\n".getBytes(StandardCharsets.US_ASCII));
        if (headerEnd < 0) {
            return HttpParse.more();
        }
        int lineEnd = indexOf(raw, "\r\n".getBytes(StandardCharsets.US_ASCII));
        if (lineEnd <= 0 || lineEnd > headerEnd) {
            return HttpParse.failed();
        }
        String status = new String(raw, 0, lineEnd, StandardCharsets.US_ASCII);
        int first = status.indexOf(' ');
        if (first < 0 || first + 4 > status.length()) {
            return HttpParse.failed();
        }
        if (!"200".equals(status.substring(first + 1, first + 4))) {
            return HttpParse.failed();
        }
        String headers = new String(raw, lineEnd + 2, headerEnd - (lineEnd + 2), StandardCharsets.US_ASCII);
        Integer length = null;
        boolean dns = false;
        for (String line : headers.split("\r\n")) {
            int colon = line.indexOf(':');
            if (colon <= 0) {
                continue;
            }
            String name = line.substring(0, colon).trim().toLowerCase(Locale.US);
            String value = line.substring(colon + 1).trim();
            if ("content-length".equals(name)) {
                try {
                    length = Integer.valueOf(value);
                } catch (NumberFormatException error) {
                    return HttpParse.failed();
                }
            } else if ("content-type".equals(name)
                    && value.toLowerCase(Locale.US).contains("application/dns-message")) {
                dns = true;
            }
        }
        if (!dns || length == null || length < 12 || length > MAX_MESSAGE) {
            return HttpParse.failed();
        }
        int bodyAt = headerEnd + 4;
        if (raw.length < bodyAt + length) {
            return HttpParse.more();
        }
        byte[] body = new byte[length];
        System.arraycopy(raw, bodyAt, body, 0, length);
        return HttpParse.ready(body);
    }

    private static int indexOf(byte[] raw, byte[] needle) {
        if (needle.length == 0 || raw.length < needle.length) {
            return -1;
        }
        for (int i = 0; i <= raw.length - needle.length; i++) {
            boolean match = true;
            for (int j = 0; j < needle.length; j++) {
                if (raw[i + j] != needle[j]) {
                    match = false;
                    break;
                }
            }
            if (match) {
                return i;
            }
        }
        return -1;
    }

    private static String format(byte[] ip) {
        return (ip[0] & 0xff) + "." + (ip[1] & 0xff) + "." + (ip[2] & 0xff) + "." + (ip[3] & 0xff);
    }

    static final class HttpParse {
        final boolean complete;
        final byte[] body;

        private HttpParse(boolean complete, byte[] body) {
            this.complete = complete;
            this.body = body;
        }

        static HttpParse more() { return new HttpParse(false, null); }
        static HttpParse failed() { return new HttpParse(true, null); }
        static HttpParse ready(byte[] body) { return new HttpParse(true, body); }
    }
}
