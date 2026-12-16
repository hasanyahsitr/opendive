"""Two disposable native windows for the Windows approval and focus test."""
import os
import tkinter as tk

assert os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted"
root = tk.Tk()
root.title("OpenDive fixture editor")
root.geometry("350x180+20+40")
other = tk.Toplevel(root)
other.title("OpenDive fixture background")
other.geometry("280x160+430+40")
entry = tk.Entry(root)
entry.pack(pady=30)
root.update()
root.lift()
entry.focus_force()

def ready():
    if entry.focus_get() is not entry:
        entry.focus_force()
        root.after(50, ready)
        return
    print("ready", flush=True)
    root.after(40, received)

def received():
    if entry.get():
        root.after(200, lambda: print(entry.get(), flush=True))
    else:
        root.after(40, received)

root.after(200, ready)
root.after(15000, root.destroy)
root.mainloop()
