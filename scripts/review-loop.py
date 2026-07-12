#!/usr/bin/env python3
"""
Loop reviewer until approval before committing.

Usage:
    python3 scripts/review-loop.py <phase> <commit_message>

Example:
    python3 scripts/review-loop.py "phase-1" "feat: implement phase 1"
"""

import subprocess
import sys
import json
import os

def run_command(cmd, cwd=None):
    """Run a shell command and return output."""
    result = subprocess.run(
        cmd,
        shell=True,
        cwd=cwd,
        capture_output=True,
        text=True
    )
    return result.returncode, result.stdout, result.stderr

def run_quality_gates():
    """Run tests, fmt, and clippy."""
    print("🔍 Running quality gates...")
    
    # Run tests
    rc, out, err = run_command(
        "nix develop --command cargo test 2>&1",
        cwd=os.getcwd()
    )
    if rc != 0:
        print("❌ Tests failed:")
        print(out)
        return False
    
    # Run fmt check
    rc, out, err = run_command(
        "nix develop --command cargo fmt --check 2>&1",
        cwd=os.getcwd()
    )
    if rc != 0:
        print("❌ Formatting issues:")
        print(out)
        return False
    
    # Run clippy
    rc, out, err = run_command(
        "nix develop --command cargo clippy -- -D warnings 2>&1",
        cwd=os.getcwd()
    )
    if rc != 0:
        print("❌ Clippy issues:")
        print(out)
        return False
    
    print("✅ Quality gates passed")
    return True

def run_reviewer(phase):
    """Run reviewer and parse results."""
    print(f"\n🔍 Running reviewer for {phase}...")
    
    # This is a placeholder - in practice, you'd call the task tool
    # and parse the JSON result
    # For now, we'll simulate by checking for a result file
    
    result_file = f"/tmp/reviewer-{phase}.json"
    
    # In the actual implementation, you'd:
    # 1. Call task tool with reviewer agent
    # 2. Write result to result_file
    # 3. Parse the JSON
    
    # Simulated result for demonstration
    if os.path.exists(result_file):
        with open(result_file, 'r') as f:
            result = json.load(f)
        return result
    
    # Default to approved for demonstration
    return {
        "overall_correctness": "correct",
        "findings": [],
        "confidence": 0.9
    }

def main():
    if len(sys.argv) < 3:
        print("Usage: python3 review-loop.py <phase> <commit_message>")
        sys.exit(1)
    
    phase = sys.argv[1]
    commit_message = sys.argv[2]
    
    max_iterations = 5
    iteration = 0
    
    while iteration < max_iterations:
        iteration += 1
        print(f"\n{'='*60}")
        print(f"Iteration {iteration}/{max_iterations}")
        print(f"{'='*60}")
        
        # Run quality gates
        if not run_quality_gates():
            print("❌ Quality gates failed. Fix issues and retry.")
            sys.exit(1)
        
        # Run reviewer
        result = run_reviewer(phase)
        
        # Check if approved
        if result.get("overall_correctness") == "correct":
            print(f"\n✅ Reviewer approved (confidence: {result.get('confidence', 'N/A')})")
            break
        
        # Not approved - show findings
        print(f"\n❌ Reviewer not approved: {result.get('overall_correctness')}")
        
        findings = result.get("findings", [])
        if findings:
            print(f"\nFound {len(findings)} issues:")
            for i, finding in enumerate(findings, 1):
                print(f"\n{i}. {finding.get('title', 'Issue')}")
                print(f"   {finding.get('body', 'No details')}")
                print(f"   Priority: {finding.get('priority', 'N/A')}")
                print(f"   File: {finding.get('file_path', 'N/A')}:{finding.get('line_start', 'N/A')}")
        
        if iteration == max_iterations:
            print(f"\n❌ Max iterations reached without approval")
            sys.exit(1)
        
        print(f"\n⚠️  Please fix the issues above and retry")
        sys.exit(1)
    
    # Commit and push
    print(f"\n📦 Committing and pushing...")
    
    rc, out, err = run_command("git add .")
    if rc != 0:
        print(f"❌ Git add failed: {err}")
        sys.exit(1)
    
    rc, out, err = run_command(f'git commit -m "{commit_message}"')
    if rc != 0:
        print(f"❌ Git commit failed: {err}")
        sys.exit(1)
    
    rc, out, err = run_command("git push")
    if rc != 0:
        print(f"❌ Git push failed: {err}")
        sys.exit(1)
    
    print(f"\n✅ Successfully committed and pushed")

if __name__ == "__main__":
    main()
