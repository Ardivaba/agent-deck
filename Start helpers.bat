@echo off
rem Asks Agent Deck to start four helpers: Claude panes that take the other PC's jobs by themselves.
rem It opens a question first; what they are told stands in helpers.txt.
start "" "%~dp0agent-deck.exe" --helpers 4
