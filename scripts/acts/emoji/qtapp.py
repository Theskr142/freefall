import sys
from PySide6.QtWidgets import QApplication,QPlainTextEdit,QLineEdit
a=QApplication([]); one=len(sys.argv)>2; t=QLineEdit() if one else QPlainTextEdit(); t.setWindowTitle("FFT qt"); t.setGeometry(20,60,500,300); t.show(); t.activateWindow(); t.setFocus()
t.textChanged.connect(lambda *_: open(sys.argv[1],"w",encoding="utf-8",errors="backslashreplace").write(t.text() if one else t.toPlainText())); a.exec()
