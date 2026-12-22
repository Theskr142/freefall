import http.server,json
orders=[]
PAGE=open(__import__('os').path.join(__import__('os').path.dirname(__import__('os').path.abspath(__file__)),'page.html'),encoding='utf-8').read()
class H(http.server.BaseHTTPRequestHandler):
    def log_message(s,*a): pass
    def out(s,t,b):
        b=b.encode(); s.send_response(200); s.send_header('Content-Type',t); s.send_header('Content-Length',str(len(b))); s.end_headers(); s.wfile.write(b)
    def do_GET(s):
        if s.path=='/orders': return s.out('text/plain',str(len(orders)))
        if s.path=='/reset': orders.clear(); return s.out('text/plain','0')
        s.out('text/html; charset=utf-8',PAGE)
    def do_POST(s):
        import time; s.rfile.read(int(s.headers.get('Content-Length',0))); orders.append(1); time.sleep(.4); s.out('text/html; charset=utf-8','<title>FX thanks</title>Thank you')
http.server.ThreadingHTTPServer(('127.0.0.1',8913),H).serve_forever()
