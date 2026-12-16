"""Minimal white canvas for the isolated Xvfb input test."""
import os
import tkinter as tk

root = tk.Tk()
root.title("OpenDive fixture")
root.overrideredirect(True)
root.attributes("-topmost", True)
root.geometry("1000x1000+0+0")
canvas = tk.Canvas(root, bg="white", highlightthickness=0)
canvas.pack(fill="both", expand=True)
canvas.create_rectangle(0, 0, 1000, 214, fill="gray")
last = None


def begin(event):
    global last
    last = (event.x, event.y)


def draw(event):
    if last:
        canvas.create_line(*last, event.x, event.y, fill="#dedede" if os.getenv("OD_CLOCK_FAINT") else "black", width=1)
        begin(event)


canvas.bind("<ButtonPress-1>", begin)
# Reproduce a canvas that only observes button-down and button-up.
if not os.getenv("OD_CLOCK_ENDPOINTS_ONLY"):
    canvas.bind("<B1-Motion>", draw)
canvas.bind("<ButtonRelease-1>", draw)
root.update()
root.lift()
root.focus_force()
root.update()
print("ready", flush=True)
root.mainloop()
