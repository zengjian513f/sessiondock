"""Sanitized Kiro 2.37, CodeBuddy 2.188 and Droid 1.25 input surfaces."""
# run_validation: skip
RULE = '─' * 45
HINT = 'ask a question or describe a task ↵'
CURSOR = '\033[7m \033[0m'


def screen(source, state, text=''):
    """Replay the editor and its hardware cursor through the real PTY."""
    if state == 'login':
        return 'Select login method:\n> Login\nEnter to continue'
    lines = text.split('\n')
    if source == 'kiro':
        lite = state == 'lite'
        marker = '> ' if lite else '› '
        header = [RULE, 'kiro · Mock · 0% ctx · ~/project'] if lite else [RULE, 'Mock Model                 ~/project', '']
        if state in ('ready', 'lite', 'busy', 'narrow'):
            hint = 'Kiro is working · Type to steer · Ctrl+S to queue' if state == 'busy' else HINT
            body = [marker + CURSOR + '\033[38;5;247m' + hint + '\033[0m']
            if state == 'narrow':
                body = [marker + CURSOR + '\033[38;5;247mask a question or describe a task\033[0m', '   \033[38;5;247m↵\033[0m']
            if state in ('ready', 'narrow'):
                body += ['             \033[38;5;247m/copy to clipboard\033[0m']
            return '\n'.join(header + body) + f'\033[{len(header)+1};3H'
        if state == 'lookalike':
            return '\n'.join(header + [marker + CURSOR + HINT]) + f'\033[{len(header)+1};3H'
        if state == 'menu':
            return '\n'.join(header + ['› /', '  /model', RULE, ' esc to cancel · ↑↓ to navigate · ↵ to select']) + '\033[5;1H'
        rows = [marker + lines[0], *['  ' + line for line in lines[1:]]]
        rows[-1] += CURSOR
        return '\n'.join(header + rows) + f'\033[{len(header)+len(rows)};{3+len(lines[-1])}H'
    if source == 'codebuddy':
        if state == 'menu':
            return '\n'.join([RULE, '> ' + CURSOR, RULE, 'model low', '! for bash mode', '/ for commands']) + '\033[2;3H'
        rows = ['> ' + lines[0], *['  ' + line for line in lines[1:]]]
        rows[-1] += CURSOR
        return '\n'.join([RULE, *rows, RULE, 'model low · ← for agents · ? for shortcuts']) + f'\033[{1+len(rows)};{3+len(lines[-1])}H'

    hint = '\033[7mD\033[2;27mroid will research and plan before making changes\033[0m'
    draft = state in ('draft', 'pasted')
    content = list(lines) if draft else [hint]
    if draft:
        content[-1] += CURSOR
    if state == 'wsl':
        return ' > ' + hint + '\n\n? for help\n'
    if state == 'unfocused':
        content = ['\033[2mDroid will research and plan before making changes\033[0m']
    rows = [('│ > ' if i == 0 else '│   ') + line + '    │' for i, line in enumerate(content)]
    status = ('[⏱ 2s] ? for help' if state == 'busy' else '? for help') + '                 IDE ◌'
    footer = ['   /model   Switch model', status] if state == 'menu' else [status]
    return '\n'.join(['╭' + RULE + '╮', *rows, '╰' + RULE + '╯', *footer, ''])
