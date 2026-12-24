def edit(p, old, new, count=1):
    s=open(p).read(); assert s.count(old)==count,(p,old,s.count(old)); open(p,'w').write(s.replace(old,new))
p='src/app/jobwin_glue.rs'
edit(p,'''    /// The hint, while it is due.''','''    /// Another key: what it says has the status line.
    pub(super) fn drop_esc_hint(&mut self) {
        self.jobwin.hint_until = None;
    }

    /// The hint, while it is due.''')
p='src/app.rs'
edit(p,'''            self.last_input = Some((self.mono)());
        }
        // (a modifier alone does nothing yet)''','''            self.last_input = Some((self.mono)());
            if key.code != KeyCode::Esc {
                self.drop_esc_hint();
            }
        }
        // (a modifier alone does nothing yet)''') if False else None
s=open(p).read()
old='''        if key.kind != KeyEventKind::Release && !matches!(key.code, KeyCode::Modifier(_)) {
            self.last_input = Some((self.mono)());
'''
assert s.count(old)==1
s=s.replace(old,old+'''            if key.code != KeyCode::Esc {
                self.drop_esc_hint();
            }
''')
open(p,'w').write(s)
edit(p,'''                } else if let Some(id) = self
                    .beside()
                    .iter()
                    .map(|b| b.id)
                    .find(|id| !self.panel_esc_spares(*id))
                {
                    self.cancel_beside(id);
                } else if !self.beside().is_empty() {
                    self.say_esc_spares();
                } else if''','''                } else if let Some(id) = self.beside().first().map(|b| b.id) {
                    if self.panel_esc_spares(id) {
                        self.say_esc_spares();
                    } else {
                        self.cancel_beside(id);
                    }
                } else if''')
