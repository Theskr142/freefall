import http.server,os,sys
LOG=open(sys.argv[1],"a",encoding="utf-8",buffering=1); P=open(sys.argv[2],"rb").read(); A="C:/n/arrive"
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(s):
        out=P
        if s.path=="/arrive":
            out=b"0"
            if os.path.exists(A): os.remove(A); out=b"1"
        s.send_response(200); s.send_header("Content-Type","text/html; charset=utf-8"); s.send_header("Cache-Control","no-store"); s.end_headers(); s.wfile.write(out)
    def do_POST(s):
        print(s.rfile.read(int(s.headers["Content-Length"])).decode(),file=LOG); s.send_response(204); s.end_headers()
    def log_message(s,*a): pass
http.server.ThreadingHTTPServer(("127.0.0.1",8912),H).serve_forever()
